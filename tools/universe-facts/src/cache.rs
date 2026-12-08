//! The Redis hash the scanner reads (#226): `facts:universe`, one field per
//! symbol, each value a small JSON object of that symbol's facts. The scanner
//! stays database-free by reading this instead of Postgres.
//!
//! The hash is built under a scratch key and RENAMEd into place, so a reader
//! sees last night's hash or tonight's, never one half-written. It carries a
//! TTL: if the job stops running, the facts read as absent rather than
//! quietly ageing. Like the scanner's own board key, it lives outside
//! `lvc:quote:*`, which the order path's freshness gate reads.

use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::Serialize;

use crate::Fact;

pub const FACTS_KEY: &str = "facts:universe";
const SCRATCH_KEY: &str = "facts:universe:next";

/// Fields per HSET.
const CHUNK: usize = 1_000;

/// One field's value. Decimals are strings (CLAUDE.md principle 4), and an
/// absent fact is an explicit `null`.
#[derive(Debug, Serialize)]
struct Value<'a> {
    as_of: String,
    exchange: &'a str,
    asset_class: Option<&'a str>,
    market_cap_usd: Option<String>,
    shares_outstanding: Option<u64>,
    cap_tier: Option<&'static str>,
    sic_code: Option<&'a str>,
    adv20: Option<String>,
}

pub fn value(f: &Fact, as_of: NaiveDate) -> String {
    let s = |d: Option<Decimal>| d.map(|d| d.normalize().to_string());
    serde_json::to_string(&Value {
        as_of: as_of.to_string(),
        exchange: &f.exchange,
        asset_class: f.asset_class.as_deref(),
        market_cap_usd: s(f.market_cap_usd),
        shares_outstanding: f.shares_outstanding,
        cap_tier: f.cap_tier.map(|t| t.as_str()),
        sic_code: f.sic_code.as_deref(),
        adv20: s(f.adv20),
    })
    .expect("a struct of strings and numbers serializes")
}

/// Replace the hash with `facts`. Does nothing for an empty list: an empty
/// run never reaches here (main refuses to write one), and an empty hash
/// cannot be RENAMEd into place anyway.
pub async fn hydrate(
    conn: &mut redis::aio::MultiplexedConnection,
    facts: &[Fact],
    as_of: NaiveDate,
    ttl_secs: u64,
) -> redis::RedisResult<()> {
    if facts.is_empty() {
        return Ok(());
    }
    redis::cmd("DEL")
        .arg(SCRATCH_KEY)
        .query_async::<()>(conn)
        .await?;
    for chunk in facts.chunks(CHUNK) {
        let mut cmd = redis::cmd("HSET");
        cmd.arg(SCRATCH_KEY);
        for f in chunk {
            cmd.arg(&f.symbol).arg(value(f, as_of));
        }
        cmd.query_async::<()>(conn).await?;
    }
    // The TTL is set before the RENAME, which carries it over.
    redis::cmd("EXPIRE")
        .arg(SCRATCH_KEY)
        .arg(ttl_secs)
        .query_async::<()>(conn)
        .await?;
    redis::cmd("RENAME")
        .arg(SCRATCH_KEY)
        .arg(FACTS_KEY)
        .query_async::<()>(conn)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CapTier;
    use rust_decimal_macros::dec;

    #[test]
    fn a_value_carries_every_fact_and_nulls_for_the_absent_ones() {
        let as_of = NaiveDate::from_ymd_opt(2026, 10, 16).unwrap();
        let mnr = Fact {
            symbol: "MNR".into(),
            exchange: "NYSE".into(),
            asset_class: Some("UNIT".into()),
            market_cap_usd: Some(dec!(1809717338.96)),
            shares_outstanding: Some(166_948_094),
            cap_tier: Some(CapTier::Small),
            sic_code: Some("1311".into()),
            adv20: Some(dec!(512345.50)),
        };
        let v: serde_json::Value = serde_json::from_str(&value(&mnr, as_of)).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "as_of": "2026-10-16",
                "exchange": "NYSE",
                "asset_class": "UNIT",
                "market_cap_usd": "1809717338.96",
                "shares_outstanding": 166_948_094u64,
                "cap_tier": "small",
                "sic_code": "1311",
                "adv20": "512345.5"
            })
        );

        let bare = Fact {
            symbol: "BAC.PRL".into(),
            exchange: "NYSE".into(),
            asset_class: None,
            market_cap_usd: None,
            shares_outstanding: None,
            cap_tier: None,
            sic_code: None,
            adv20: None,
        };
        let v: serde_json::Value = serde_json::from_str(&value(&bare, as_of)).unwrap();
        for k in [
            "asset_class",
            "market_cap_usd",
            "shares_outstanding",
            "cap_tier",
            "sic_code",
            "adv20",
        ] {
            assert!(v[k].is_null(), "{k} is null, not defaulted");
        }
    }

    fn fact(symbol: &str, adv20: Option<Decimal>) -> Fact {
        Fact {
            symbol: symbol.into(),
            exchange: "NASDAQ".into(),
            asset_class: Some("CS".into()),
            market_cap_usd: None,
            shares_outstanding: None,
            cap_tier: None,
            sic_code: None,
            adv20,
        }
    }

    /// The scanner reads this hash (#231). Both sides name the key, and the
    /// scanner parses what [`value`] writes: a value it could not read would
    /// leave every board without its volume ratio, silently.
    #[test]
    fn the_scanner_reads_what_this_writes() {
        assert_eq!(FACTS_KEY, scanner::facts::FACTS_KEY);
        let as_of = NaiveDate::from_ymd_opt(2026, 10, 16).unwrap();
        for adv20 in [Some(dec!(512345.50)), None] {
            let read = scanner::facts::parse_fact(&value(&fact("X", adv20), as_of));
            assert_eq!(
                read,
                Some(scanner::facts::UniverseFact {
                    as_of,
                    adv20: adv20.map(|d| d.normalize()),
                    market_cap_usd: None,
                    cap_tier: None,
                    sic_code: None,
                }),
                "{adv20:?}"
            );
        }
        // The filter bar's fields (2026-12-07): cap, its band and the SIC.
        let mut full = fact("Y", None);
        full.market_cap_usd = Some(dec!(4500000000.00));
        full.cap_tier = Some(CapTier::Mid);
        full.sic_code = Some("3674".into());
        let read = scanner::facts::parse_fact(&value(&full, as_of)).unwrap();
        assert_eq!(read.market_cap_usd, Some(dec!(4500000000)));
        assert_eq!(read.cap_tier.as_deref(), Some("mid"));
        assert_eq!(read.sic_code.as_deref(), Some("3674"));
    }

    /// idea-scout's swing funnel reads this hash too (F-44 D): its cap-tier,
    /// security-type and blank-check rules. Both sides name the key, and it
    /// parses every fact [`value`] writes, absent ones as absent: a value it
    /// could not read would quietly switch those rules off for the symbol.
    #[test]
    fn idea_scout_reads_what_this_writes() {
        use idea_scout::facts::{parse_fact, UniverseFacts};

        assert_eq!(FACTS_KEY, idea_scout::facts::FACTS_KEY);
        let as_of = NaiveDate::from_ymd_opt(2026, 10, 16).unwrap();
        let mnr = Fact {
            symbol: "MNR".into(),
            exchange: "NYSE".into(),
            asset_class: Some("UNIT".into()),
            market_cap_usd: Some(dec!(1809717338.96)),
            shares_outstanding: Some(166_948_094),
            cap_tier: Some(CapTier::Small),
            sic_code: Some("6770".into()),
            adv20: Some(dec!(512345.50)),
        };
        assert_eq!(
            parse_fact(&value(&mnr, as_of)),
            Some(UniverseFacts {
                as_of,
                exchange: Some("NYSE".into()),
                asset_class: Some("UNIT".into()),
                market_cap_usd: Some(dec!(1809717338.96)),
                shares_outstanding: Some(166_948_094),
                cap_tier: Some("small".into()),
                sic_code: Some("6770".into()),
                adv20: Some(dec!(512345.5)),
            })
        );

        let bare = fact("BARE", None);
        let read = parse_fact(&value(&bare, as_of)).unwrap();
        assert_eq!(
            read,
            UniverseFacts {
                as_of,
                exchange: Some("NASDAQ".into()),
                asset_class: Some("CS".into()),
                market_cap_usd: None,
                shares_outstanding: None,
                cap_tier: None,
                sic_code: None,
                adv20: None,
            }
        );

        // Every tier reads back under a name idea-scout's
        // IDEA_SWING_EXCLUDED_CAP_TIERS accepts, and together they are its
        // list: a tier written under another name would match no exclusion.
        let read: Vec<String> = [
            CapTier::Nano,
            CapTier::Micro,
            CapTier::Small,
            CapTier::Mid,
            CapTier::Large,
        ]
        .into_iter()
        .map(|tier| {
            let f = Fact {
                cap_tier: Some(tier),
                ..fact("T", None)
            };
            parse_fact(&value(&f, as_of)).unwrap().cap_tier.unwrap()
        })
        .collect();
        assert_eq!(read, idea_scout::config::CAP_TIERS);
        for tier in &read {
            let swing = idea_scout::config::SwingConfig::resolve(|key| {
                (key == "IDEA_SWING_EXCLUDED_CAP_TIERS").then(|| tier.clone())
            })
            .unwrap_or_else(|e| panic!("{tier}: {e:#}"));
            assert_eq!(swing.excluded_cap_tiers, std::slice::from_ref(tier));
        }
    }

    /// The real round trip through Redis: HSET, EXPIRE and RENAME here, the
    /// scanner's HMGET there.
    #[tokio::test]
    #[ignore = "requires FACTS_TEST_REDIS (a Redis URL)"]
    async fn the_scanner_reads_back_a_replaced_hash() {
        let url = std::env::var("FACTS_TEST_REDIS").expect("FACTS_TEST_REDIS");
        let client = redis::Client::open(url).unwrap();
        let mut conn = client.get_multiplexed_async_connection().await.unwrap();
        let as_of = NaiveDate::from_ymd_opt(2026, 10, 16).unwrap();

        hydrate(
            &mut conn,
            &[fact("AAPL", Some(dec!(55123456.75))), fact("THIN", None)],
            as_of,
            600,
        )
        .await
        .unwrap();

        let symbols: Vec<String> = ["AAPL", "THIN", "NOTHERE"].map(String::from).to_vec();
        let read = scanner::facts::read_facts(&mut conn, &symbols)
            .await
            .unwrap();
        assert_eq!(read.len(), 2, "a symbol with no field is absent");
        assert_eq!(read["AAPL"].adv20, Some(dec!(55123456.75)));
        assert_eq!(read["AAPL"].as_of, as_of);
        assert_eq!(read["THIN"].adv20, None);

        let ttl: i64 = redis::cmd("TTL")
            .arg(FACTS_KEY)
            .query_async(&mut conn)
            .await
            .unwrap();
        assert!(
            (1..=600).contains(&ttl),
            "the TTL survives the RENAME: {ttl}"
        );
    }
}
