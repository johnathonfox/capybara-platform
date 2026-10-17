//! The `universe_facts` table (marketdata DB; the consolidator's migration
//! `0006_universe_facts.sql` creates it).
//!
//! A run replaces the whole table in one transaction, so a reader sees last
//! night's rows or tonight's, never a mix. DELETE rather than TRUNCATE: TRUNCATE
//! would lock readers out until the commit.

use chrono::NaiveDate;
use rust_decimal::Decimal;
use sqlx::PgPool;

use crate::Fact;

/// Rows per INSERT. Each row binds as one element of eight arrays, so this
/// bounds the statement's size, not its parameter count.
const CHUNK: usize = 2_000;

/// Replace every row with `facts`, all stamped `as_of`.
pub async fn replace(pool: &PgPool, facts: &[Fact], as_of: NaiveDate) -> sqlx::Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM universe_facts")
        .execute(&mut *tx)
        .await?;
    for chunk in facts.chunks(CHUNK) {
        let symbol: Vec<&str> = chunk.iter().map(|f| f.symbol.as_str()).collect();
        let exchange: Vec<&str> = chunk.iter().map(|f| f.exchange.as_str()).collect();
        let asset_class: Vec<Option<&str>> =
            chunk.iter().map(|f| f.asset_class.as_deref()).collect();
        let cap: Vec<Option<Decimal>> = chunk.iter().map(|f| f.market_cap_usd).collect();
        // Shares outstanding run to ~1e10; BIGINT holds them.
        let shares: Vec<Option<i64>> = chunk
            .iter()
            .map(|f| f.shares_outstanding.and_then(|n| i64::try_from(n).ok()))
            .collect();
        let tier: Vec<Option<&str>> = chunk
            .iter()
            .map(|f| f.cap_tier.map(|t| t.as_str()))
            .collect();
        let sic: Vec<Option<&str>> = chunk.iter().map(|f| f.sic_code.as_deref()).collect();
        let adv20: Vec<Option<Decimal>> = chunk.iter().map(|f| f.adv20).collect();
        sqlx::query(
            "INSERT INTO universe_facts \
               (symbol, exchange, asset_class, market_cap_usd, shares_outstanding, \
                cap_tier, sic_code, adv20, as_of) \
             SELECT s, e, c, m, n, t, i, a, $9 \
             FROM UNNEST($1::text[], $2::text[], $3::text[], $4::numeric[], \
                         $5::int8[], $6::text[], $7::text[], $8::numeric[]) \
               AS u(s, e, c, m, n, t, i, a)",
        )
        .bind(&symbol)
        .bind(&exchange)
        .bind(&asset_class)
        .bind(&cap)
        .bind(&shares)
        .bind(&tier)
        .bind(&sic)
        .bind(&adv20)
        .bind(as_of)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await
}

/// What the table holds now, read back after the commit for the run's log:
/// rows, and the oldest and newest `as_of` (equal after a clean run).
#[derive(Debug, PartialEq, Eq)]
pub struct Stored {
    pub rows: i64,
    pub min_as_of: Option<NaiveDate>,
    pub max_as_of: Option<NaiveDate>,
    pub with_cap: i64,
    pub with_adv20: i64,
}

pub async fn read_back(pool: &PgPool) -> sqlx::Result<Stored> {
    let (rows, min_as_of, max_as_of, with_cap, with_adv20): (
        i64,
        Option<NaiveDate>,
        Option<NaiveDate>,
        i64,
        i64,
    ) = sqlx::query_as(
        "SELECT count(*), min(as_of), max(as_of), \
                count(market_cap_usd), count(adv20) \
         FROM universe_facts",
    )
    .fetch_one(pool)
    .await?;
    Ok(Stored {
        rows,
        min_as_of,
        max_as_of,
        with_cap,
        with_adv20,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CapTier;
    use rust_decimal_macros::dec;

    /// A pool on `TIMESCALE_TEST_URL` with the consolidator's own migrations
    /// applied: the real schema, as `tools/backfill`'s tests do it.
    async fn migrated_pool() -> PgPool {
        let url = std::env::var("TIMESCALE_TEST_URL").expect("TIMESCALE_TEST_URL");
        let pool = PgPool::connect(&url).await.expect("connect");
        sqlx::migrate!("../../services/consolidator/migrations")
            .run(&pool)
            .await
            .expect("consolidator migrations");
        pool
    }

    fn fact(symbol: &str) -> Fact {
        Fact {
            symbol: symbol.to_string(),
            exchange: "NASDAQ".to_string(),
            asset_class: None,
            market_cap_usd: None,
            shares_outstanding: None,
            cap_tier: None,
            sic_code: None,
            adv20: None,
        }
    }

    /// A second run replaces the first entirely, and an absent fact is stored
    /// as NULL, not as zero.
    #[tokio::test]
    #[ignore = "requires TIMESCALE_TEST_URL to a running Postgres/TimescaleDB"]
    async fn a_run_replaces_the_table_and_stores_absent_facts_as_null() {
        let pool = migrated_pool().await;
        let first = vec![fact("OLD1"), fact("OLD2")];
        replace(
            &pool,
            &first,
            NaiveDate::from_ymd_opt(2026, 10, 15).unwrap(),
        )
        .await
        .unwrap();

        let mut aapl = fact("AAPL");
        aapl.asset_class = Some("CS".into());
        aapl.market_cap_usd = Some(dec!(4991209560000));
        aapl.shares_outstanding = Some(14_594_180_000);
        aapl.cap_tier = Some(CapTier::Large);
        aapl.sic_code = Some("3571".into());
        aapl.adv20 = Some(dec!(55123456.75));
        let as_of = NaiveDate::from_ymd_opt(2026, 10, 16).unwrap();
        replace(&pool, &[aapl, fact("BAC.PRL")], as_of)
            .await
            .unwrap();

        let stored = read_back(&pool).await.unwrap();
        assert_eq!(
            stored,
            Stored {
                rows: 2,
                min_as_of: Some(as_of),
                max_as_of: Some(as_of),
                with_cap: 1,
                with_adv20: 1,
            }
        );
        let row: (
            String,
            Option<Decimal>,
            Option<i64>,
            Option<String>,
            Option<Decimal>,
        ) = sqlx::query_as(
            "SELECT asset_class, market_cap_usd, shares_outstanding, cap_tier, adv20 \
                 FROM universe_facts WHERE symbol = 'AAPL'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            row,
            (
                "CS".into(),
                Some(dec!(4991209560000)),
                Some(14_594_180_000),
                Some("large".into()),
                Some(dec!(55123456.75))
            )
        );
        let null: (Option<String>, Option<Decimal>, Option<String>) = sqlx::query_as(
            "SELECT asset_class, market_cap_usd, cap_tier FROM universe_facts \
             WHERE symbol = 'BAC.PRL'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(null, (None, None, None));
    }
}
