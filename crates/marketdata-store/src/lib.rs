//! Shared Timescale `md_bars_1m` reader. Extracted from three byte-duplicated
//! copies (`services/agent-runner/src/factory/bars.rs`,
//! `tools/backtester/src/timescale_bars.rs`, and the read half of
//! `services/consolidator/src/db.rs`) — see
//! `docs/superpowers/plans/2026-07-23-timescale-hardening.md` Task 1. Each
//! call site now wraps this crate (thin re-export + its own error mapping)
//! rather than repeating the connection/query logic.
//!
//! This crate is READ-ONLY, and `services/consolidator` owns the SCHEMA:
//! `db.rs::run_migrations` +
//! `services/consolidator/migrations/0001_market_hypertables.sql`. Nothing
//! here creates the table or runs a migration — the write-specific
//! `run_migrations`/`ensure_database` stay local to the consolidator.
//!
//! The consolidator is no longer the sole WRITER, and the distinction matters.
//! `tools/backfill` (a batch job, per CLAUDE.md's "only feed handlers and
//! batch jobs touch vendors") inserts vendor history directly, under its own
//! `source` and with `ON CONFLICT DO NOTHING`, so it never edits a row the
//! consolidator wrote. Schema ownership stayed single; row ownership did not.
//! That is why `fetch_bars` takes a `source` and dedupes by minute — see its
//! docs. If a third writer ever appears, that is the invariant to re-check,
//! not this comment.
//!
//! The database name comes from `MARKETDATA_DB` (default `marketdata`), NOT
//! the shared `PGDATABASE` (which app services set to `trading`). Market
//! data lives in its own database so the consolidator's `sqlx` migrations
//! never collide with core-api's in the `trading` DB.

use rust_decimal::Decimal;
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use sqlx::Row;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum MarketDataStoreError {
    #[error("querying md_bars_1m: {0}")]
    Query(#[source] sqlx::Error),
    #[error("reading bar row: {0}")]
    Row(#[source] sqlx::Error),
}

/// Postgres connection parameters, each an env var with a dev-safe default.
pub struct PgConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub database: String,
}

impl PgConfig {
    /// Read connection parts from the environment.
    pub fn from_env() -> Self {
        Self {
            host: common::config::env_or("PGHOST", "localhost"),
            port: common::config::env_parse("PGPORT", 5432),
            user: common::config::env_or("PGUSER", "trading"),
            password: common::config::env_or("PGPASSWORD", "trading"),
            database: common::config::env_or("MARKETDATA_DB", "marketdata"),
        }
    }
}

/// Build sqlx connect options from the parts (no URL string, keeps the
/// password out of any logged/serialized DSN).
pub fn build_options(cfg: &PgConfig) -> PgConnectOptions {
    PgConnectOptions::new()
        .host(&cfg.host)
        .port(cfg.port)
        .username(&cfg.user)
        .password(&cfg.password)
        .database(&cfg.database)
}

/// Open a pooled connection to the configured database.
pub async fn connect(cfg: &PgConfig) -> Result<PgPool, sqlx::Error> {
    PgPoolOptions::new()
        .max_connections(common::config::env_parse("PG_POOL_MAX_CONNECTIONS", 8u32))
        .connect_with(build_options(cfg))
        .await
}

/// Fetches 1m bars for `instrument_id`/`span` in `[from_ns, to_ns)`, ordered
/// by `ts_open_ns`, **at most one bar per minute**. No rows -> `Ok(vec![])` —
/// an empty range/result, not an error; callers decide what an empty result
/// means (skip this cycle, empty backtest input, etc).
///
/// # `source`, and why the `DISTINCT ON` is load bearing
///
/// `md_bars_1m` is unique on `(ts_open, instrument_id, span, source)` — SOURCE
/// INCLUDED — while this query originally filtered on `instrument_id` and
/// `span` only. That was correct exactly as long as one writer existed. The
/// moment the same minute is available from two sources (the consolidator
/// building bars from Coinbase/Kraken trades, and a vendor backfill writing
/// `ALPACA_CRYPTO`), every overlapping minute returns TWO rows and every
/// caller silently consumes a duplicated bar series: doubled volume, phantom
/// intra-minute whipsaw, and a backtest that is wrong without erroring.
///
/// So there are two defences, and they are not redundant:
///
/// - `source: Some(s)` restricts to one writer. The backtest path pins a
///   source, because a strategy must be judged against one venue's prices,
///   not a blend of whichever venues happened to be connected.
/// - `source: None` means "whatever is available" — for display paths that
///   want the fullest series — and `DISTINCT ON (ts_open_ns)` still collapses
///   a contested minute to a single deterministic row (lowest `source`
///   ordinal). None is not an invitation to duplicates.
pub async fn fetch_bars(
    pool: &PgPool,
    instrument_id: &str,
    span: &str,
    source: Option<i16>,
    session: common::session::Session,
    from_ns: i64,
    to_ns: i64,
) -> Result<Vec<spec_engine::Bar>, MarketDataStoreError> {
    let mut bars = Vec::new();
    for_each_bar(
        pool,
        instrument_id,
        span,
        source,
        session,
        from_ns,
        to_ns,
        |bar| bars.push(bar),
    )
    .await?;
    Ok(bars)
}

/// [`fetch_bars`]' bars handed to `on_bar` one at a time, as each row arrives:
/// the same query, order and session filter, with nothing held. Returns how
/// many it handed over.
///
/// For a caller that keeps a bounded part of a long range (BACKLOG `F-38`).
/// The paper host stores three years of minutes, and `bot-runtime`'s warm-up
/// asked for all of them for a daily strategy. Read with `fetch_all`, every
/// row and every bar was held at once (275 MiB for 752k rows), and the runner
/// was OOM-killed at its 256 Mi limit on each boot.
#[allow(clippy::too_many_arguments)]
pub async fn for_each_bar(
    pool: &PgPool,
    instrument_id: &str,
    span: &str,
    source: Option<i16>,
    session: common::session::Session,
    from_ns: i64,
    to_ns: i64,
    mut on_bar: impl FnMut(spec_engine::Bar),
) -> Result<usize, MarketDataStoreError> {
    use futures_util::TryStreamExt;

    let mut rows = sqlx::query(
        "SELECT DISTINCT ON (ts_open_ns) ts_open_ns, open, high, low, close, volume \
         FROM md_bars_1m \
         WHERE instrument_id = $1 AND span = $2 AND ts_open_ns >= $3 AND ts_open_ns < $4 \
           AND ($5::smallint IS NULL OR source = $5) \
         ORDER BY ts_open_ns, source",
    )
    .bind(instrument_id)
    .bind(span)
    .bind(from_ns)
    .bind(to_ns)
    .bind(source)
    .fetch(pool);

    let mut handed = 0;
    while let Some(row) = rows.try_next().await.map_err(MarketDataStoreError::Query)? {
        let ts_ns: i64 = row
            .try_get("ts_open_ns")
            .map_err(MarketDataStoreError::Row)?;
        // Session filtering happens HERE rather than in SQL so that exactly
        // one definition of "regular hours" exists (`common::session`), shared
        // with the live path. A SQL predicate would be a second one, free to
        // drift, and a backtest that disagrees with live about when a strategy
        // may act cannot falsify anything.
        if !session.admits(ts_ns) {
            continue;
        }
        let open: Decimal = row.try_get("open").map_err(MarketDataStoreError::Row)?;
        let high: Decimal = row.try_get("high").map_err(MarketDataStoreError::Row)?;
        let low: Decimal = row.try_get("low").map_err(MarketDataStoreError::Row)?;
        let close: Decimal = row.try_get("close").map_err(MarketDataStoreError::Row)?;
        let volume: Option<Decimal> = row.try_get("volume").map_err(MarketDataStoreError::Row)?;
        on_bar(spec_engine::Bar {
            ts_ns,
            open,
            high,
            low,
            close,
            volume: volume.unwrap_or(Decimal::ZERO),
        });
        handed += 1;
    }
    Ok(handed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_options_maps_every_part() {
        let cfg = PgConfig {
            host: "db.internal".to_string(),
            port: 6000,
            user: "someone".to_string(),
            password: "secret".to_string(),
            database: "ticks".to_string(),
        };
        let opts = build_options(&cfg);
        assert_eq!(opts.get_host(), "db.internal");
        assert_eq!(opts.get_port(), 6000);
        assert_eq!(opts.get_username(), "someone");
        assert_eq!(opts.get_database(), Some("ticks"));
    }

    // No other test in this crate asserts on `MARKETDATA_DB`, so these
    // set/remove calls don't collide with another test's value expectations.
    // Guards the collision fix: readers must default to the market-data
    // database, never the app DB that core-api's migrations own.
    #[test]
    fn from_env_defaults_database_to_marketdata_not_the_app_db() {
        std::env::remove_var("MARKETDATA_DB");
        assert_eq!(PgConfig::from_env().database, "marketdata");

        std::env::set_var("MARKETDATA_DB", "md_override");
        assert_eq!(PgConfig::from_env().database, "md_override");
        std::env::remove_var("MARKETDATA_DB");
    }
}

/// Postgres-gated (`#[ignore]`): a REAL `md_bars_1m` table, created as a
/// PLAIN table (not a hypertable) — the throwaway test Postgres doesn't need
/// TimescaleDB's extension since `fetch_bars` only issues a plain `SELECT`.
/// Run with a Postgres (or TimescaleDB) container up:
/// `MARKETDATA_STORE_TEST_URL=postgres://trading:trading@localhost:5432/marketdata \
///   cargo test -p marketdata-store --lib -- --ignored`
#[cfg(test)]
mod postgres_tests {
    use super::*;
    use sqlx::postgres::PgPoolOptions;
    use sqlx::types::chrono::{DateTime, Utc};

    async fn pool() -> PgPool {
        let url = std::env::var("MARKETDATA_STORE_TEST_URL").expect("MARKETDATA_STORE_TEST_URL");
        let pool = PgPoolOptions::new().connect(&url).await.unwrap();
        ensure_md_bars_1m_table(&pool).await;
        pool
    }

    /// `CREATE TABLE IF NOT EXISTS` is NOT safe against concurrent callers in
    /// Postgres — two sessions can both pass the existence check before
    /// either commits, and the loser gets a duplicate-key error on
    /// `pg_type` (SQLSTATE `23505`) instead of a clean no-op. `cargo test`
    /// runs `#[ignore]`d tests in parallel by default, and other test files
    /// (the consolidator migration IT) may create this same table against
    /// the same database, so swallow exactly that race outcome.
    async fn ensure_md_bars_1m_table(pool: &PgPool) {
        let result = sqlx::query(
            "CREATE TABLE IF NOT EXISTS md_bars_1m ( \
                ts_open timestamptz NOT NULL, \
                instrument_id text NOT NULL, \
                span text NOT NULL, \
                source smallint NOT NULL, \
                ts_open_ns bigint NOT NULL, \
                open numeric NOT NULL, \
                high numeric NOT NULL, \
                low numeric NOT NULL, \
                close numeric NOT NULL, \
                volume numeric NOT NULL, \
                trade_count bigint NOT NULL, \
                UNIQUE (ts_open, instrument_id, span, source) \
            )",
        )
        .execute(pool)
        .await;
        if let Err(sqlx::Error::Database(db_error)) = &result {
            if db_error.code().as_deref() == Some("23505") {
                return;
            }
        }
        result.unwrap();
    }

    async fn cleanup(pool: &PgPool, instrument_id: &str) {
        sqlx::query("DELETE FROM md_bars_1m WHERE instrument_id = $1")
            .bind(instrument_id)
            .execute(pool)
            .await
            .unwrap();
    }

    fn to_timestamptz(ts_ns: i64) -> DateTime<Utc> {
        let secs = ts_ns.div_euclid(1_000_000_000);
        let nsecs = ts_ns.rem_euclid(1_000_000_000) as u32;
        DateTime::<Utc>::from_timestamp(secs, nsecs).unwrap()
    }

    async fn seed_bar(
        pool: &PgPool,
        instrument_id: &str,
        span: &str,
        ts_open_ns: i64,
        price: &str,
    ) {
        let p: Decimal = price.parse().unwrap();
        sqlx::query(
            "INSERT INTO md_bars_1m (ts_open, instrument_id, span, source, ts_open_ns, open, high, low, close, volume, trade_count) \
             VALUES ($1, $2, $3, 0, $4, $5, $5, $5, $5, 0, 1) \
             ON CONFLICT (ts_open, instrument_id, span, source) DO NOTHING",
        )
        .bind(to_timestamptz(ts_open_ns))
        .bind(instrument_id)
        .bind(span)
        .bind(ts_open_ns)
        .bind(p)
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    #[ignore]
    async fn fetch_bars_returns_seeded_rows_in_ts_open_ns_order_with_decimal_ohlcv() {
        let pool = pool().await;
        let instrument_id = "MARKETDATA-STORE-IT-ORDER.X";
        cleanup(&pool, instrument_id).await;
        seed_bar(&pool, instrument_id, "1m", 2_000, "11.0").await;
        seed_bar(&pool, instrument_id, "1m", 1_000, "10.0").await;
        seed_bar(&pool, instrument_id, "1m", 3_000, "12.0").await;

        let bars = fetch_bars(
            &pool,
            instrument_id,
            "1m",
            None,
            common::session::Session::Any,
            0,
            10_000,
        )
        .await
        .unwrap();

        assert_eq!(bars.len(), 3);
        assert_eq!(bars[0].ts_ns, 1_000);
        assert_eq!(bars[1].ts_ns, 2_000);
        assert_eq!(bars[2].ts_ns, 3_000);
        assert_eq!(bars[0].close, "10.0".parse::<Decimal>().unwrap());
        assert_eq!(bars[1].close, "11.0".parse::<Decimal>().unwrap());
        assert_eq!(bars[2].close, "12.0".parse::<Decimal>().unwrap());

        cleanup(&pool, instrument_id).await;
    }

    #[tokio::test]
    #[ignore]
    async fn fetch_bars_returns_empty_for_an_unknown_instrument() {
        let pool = pool().await;

        let bars = fetch_bars(
            &pool,
            "MARKETDATA-STORE-IT-UNKNOWN.X",
            "1m",
            None,
            common::session::Session::Any,
            0,
            10_000,
        )
        .await
        .unwrap();

        assert!(bars.is_empty());
    }

    #[tokio::test]
    #[ignore]
    async fn fetch_bars_respects_the_span_filter() {
        let pool = pool().await;
        let instrument_id = "MARKETDATA-STORE-IT-SPAN.X";
        cleanup(&pool, instrument_id).await;
        seed_bar(&pool, instrument_id, "1m", 1_000, "10.0").await;
        seed_bar(&pool, instrument_id, "5m", 1_000, "999.0").await;

        let bars = fetch_bars(
            &pool,
            instrument_id,
            "1m",
            None,
            common::session::Session::Any,
            0,
            10_000,
        )
        .await
        .unwrap();

        assert_eq!(bars.len(), 1);
        assert_eq!(bars[0].close, "10.0".parse::<Decimal>().unwrap());

        cleanup(&pool, instrument_id).await;
    }

    /// F-38: the streaming reader is `fetch_bars` without the holding — the
    /// same bars, in order, after the same session filter.
    #[tokio::test]
    #[ignore]
    async fn for_each_bar_hands_over_what_fetch_bars_returns() {
        let pool = pool().await;
        let instrument_id = "MARKETDATA-STORE-IT-STREAM.X";
        cleanup(&pool, instrument_id).await;
        let ns = |rfc3339: &str| {
            DateTime::parse_from_rfc3339(rfc3339)
                .unwrap()
                .timestamp_nanos_opt()
                .unwrap()
        };
        // 04:00 ET (pre-market), then three regular-session minutes, seeded
        // out of order.
        let pre = ns("2026-10-15T08:00:00Z");
        let rth = [
            ns("2026-10-15T14:02:00Z"),
            ns("2026-10-15T14:00:00Z"),
            ns("2026-10-15T14:01:00Z"),
        ];
        seed_bar(&pool, instrument_id, "1m", pre, "9.0").await;
        for (ts, px) in rth.iter().zip(["12.0", "10.0", "11.0"]) {
            seed_bar(&pool, instrument_id, "1m", *ts, px).await;
        }

        for session in [
            common::session::Session::Any,
            common::session::Session::UsRegularHours,
        ] {
            let mut seen = Vec::new();
            let handed = for_each_bar(
                &pool,
                instrument_id,
                "1m",
                None,
                session,
                0,
                i64::MAX,
                |bar| seen.push(bar),
            )
            .await
            .unwrap();
            let fetched = fetch_bars(&pool, instrument_id, "1m", None, session, 0, i64::MAX)
                .await
                .unwrap();
            assert_eq!(seen, fetched, "{session:?}");
            assert_eq!(handed, seen.len(), "{session:?}");
            assert!(seen.windows(2).all(|w| w[0].ts_ns < w[1].ts_ns));
        }
        let mut regular = Vec::new();
        for_each_bar(
            &pool,
            instrument_id,
            "1m",
            None,
            common::session::Session::UsRegularHours,
            0,
            i64::MAX,
            |bar| regular.push(bar.ts_ns),
        )
        .await
        .unwrap();
        assert_eq!(regular, [rth[1], rth[2], rth[0]], "pre-market dropped");

        cleanup(&pool, instrument_id).await;
    }
}
