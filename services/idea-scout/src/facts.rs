//! The universe facts (#226) the swing funnel reads: one `HMGET` of the
//! `facts:universe` hash that the nightly universe-facts job publishes, for
//! the symbols that survive stage 1's bar and broker rules (F-44 D).
//!
//! `tools/universe-facts` writes one field per symbol, each value a small
//! JSON object (`tools/universe-facts/src/cache.rs::value`, whose tests pin
//! that this reader parses what it writes). The hash carries a 5-day TTL, so
//! if the job stops running the facts read as unavailable
//! ([`FactsError::Missing`]) rather than quietly ageing.
//!
//! The funnel fails open on the facts: a Redis that cannot be reached, or a
//! hash that is not there (expired or never written: [`FactsError::Missing`]),
//! is `degraded::universe_facts_unavailable` and the facts rules are skipped,
//! and a symbol with no field, or a field without a value, is kept, never
//! dropped. Massive (the writer's source) and Alpaca spell some class shares
//! differently, and a six-day-old reference job must not decide candidacy.
//!
//! The value is our own format, so fields this reader does not know are
//! ignored (the writer may add one), and a field it cannot read is absent on
//! its own rather than costing the symbol's other facts.

use std::collections::HashMap;
use std::future::Future;
use std::str::FromStr;
use std::time::Duration;

use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::Value;

/// The hash universe-facts publishes (`tools/universe-facts/src/cache.rs`,
/// whose tests pin that the two names agree).
pub const FACTS_KEY: &str = "facts:universe";

/// How long the per-scan connection may take to open. A technical bound
/// (in-cluster Redis answers in milliseconds), not a business knob: past it
/// the scan carries on without the facts.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// How long the one `HMGET` may take to answer, for the same reason.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(5);

/// One symbol's facts as universe-facts computed them, to the session
/// `as_of`. Every fact but `as_of` may be absent: the writer writes `null`
/// for one it could not compute, and this reader treats a value it cannot
/// read the same way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UniverseFacts {
    /// The session the facts were computed to.
    pub as_of: NaiveDate,
    /// The listing venue as Massive names it.
    pub exchange: Option<String>,
    /// Massive's `security_type` as sent (`CS`, `ADRC`, `ETF`, `UNIT`, ...).
    pub asset_class: Option<String>,
    /// Market capitalization in USD.
    pub market_cap_usd: Option<Decimal>,
    pub shares_outstanding: Option<u64>,
    /// `nano`, `micro`, `small`, `mid` or `large` (#226's bands).
    pub cap_tier: Option<String>,
    /// Standard Industrial Classification code; `6770` is blank-check
    /// companies.
    pub sic_code: Option<String>,
    /// Mean daily volume over the 20 sessions ending `as_of`.
    pub adv20: Option<Decimal>,
}

/// The value as written, each fact kept as raw JSON so that one field of an
/// unexpected type is absent on its own.
#[derive(Debug, Deserialize)]
struct Raw {
    as_of: String,
    #[serde(default)]
    exchange: Option<Value>,
    #[serde(default)]
    asset_class: Option<Value>,
    #[serde(default)]
    market_cap_usd: Option<Value>,
    #[serde(default)]
    shares_outstanding: Option<Value>,
    #[serde(default)]
    cap_tier: Option<Value>,
    #[serde(default)]
    sic_code: Option<Value>,
    #[serde(default)]
    adv20: Option<Value>,
}

/// A non-empty JSON string.
fn text(v: Option<Value>) -> Option<String> {
    match v? {
        Value::String(s) if !s.trim().is_empty() => Some(s),
        _ => None,
    }
}

/// A decimal written as a string (CLAUDE.md principle 4). A JSON number is
/// not read: it would have passed through a float.
fn decimal(v: Option<Value>) -> Option<Decimal> {
    Decimal::from_str(text(v)?.trim()).ok()
}

/// One field's value, or `None` when it is not one we can read: not a JSON
/// object, or no readable `as_of`. Unknown fields are ignored, and a fact
/// that will not read is absent, never zero or a default.
pub fn parse_fact(json: &str) -> Option<UniverseFacts> {
    // An object only: serde would read a struct from an array too.
    let value: Value = serde_json::from_str(json).ok()?;
    if !value.is_object() {
        return None;
    }
    let raw = Raw::deserialize(value).ok()?;
    let as_of = NaiveDate::from_str(raw.as_of.trim()).ok()?;
    Some(UniverseFacts {
        as_of,
        exchange: text(raw.exchange),
        asset_class: text(raw.asset_class),
        market_cap_usd: decimal(raw.market_cap_usd),
        shares_outstanding: raw.shares_outstanding.and_then(|v| v.as_u64()),
        cap_tier: text(raw.cap_tier),
        sic_code: text(raw.sic_code),
        adv20: decimal(raw.adv20),
    })
}

/// `HMGET`'s answer, one value per symbol asked, as facts by symbol. A
/// symbol with no field, or an unreadable one, is absent from the map.
fn facts_by_symbol(
    symbols: &[String],
    values: Vec<Option<String>>,
) -> HashMap<String, UniverseFacts> {
    symbols
        .iter()
        .zip(values)
        .filter_map(|(symbol, value)| Some((symbol.clone(), parse_fact(value.as_deref()?)?)))
        .collect()
}

/// What `HMGET` answered for `symbols` means: the facts by symbol, or
/// [`FactsError::Missing`] when the request named symbols and not one of
/// them has a field.
///
/// `HMGET` on a key that does not exist answers a nil for every field, the
/// same as for symbols the hash lacks. The writer covers the whole market
/// the scan reads, so a whole request of survivors answered nil is the hash
/// gone (past its 5-day TTL after nightly runs failed, or never written on
/// a host whose job is suspended), not a market with no facts: read as an
/// answer, it would keep every row with no marker and claim the exclusions
/// were checked. A request that finds even one field is an answer, and a
/// symbol without one is kept as before. Asked for nothing, it answers
/// nothing.
fn read_hmget(
    symbols: &[String],
    values: Vec<Option<String>>,
) -> Result<HashMap<String, UniverseFacts>, FactsError> {
    if !symbols.is_empty() && values.iter().all(Option::is_none) {
        return Err(FactsError::Missing {
            asked: symbols.len(),
        });
    }
    Ok(facts_by_symbol(symbols, values))
}

/// Why the facts could not be read. The swing funnel fails open on any of
/// them (`degraded::universe_facts_unavailable`).
#[derive(Debug, thiserror::Error)]
pub enum FactsError {
    /// A malformed `REDIS_URL`, a connection that failed or timed out, or an
    /// `HMGET` that failed or timed out.
    #[error("universe facts unavailable: {0}")]
    Redis(#[from] redis::RedisError),
    /// The hash answered not one of the symbols asked: it is missing
    /// (expired or never written), not empty of them (`read_hmget`).
    #[error("universe facts unavailable: {FACTS_KEY} answered none of the {asked} symbols asked (missing or expired)")]
    Missing { asked: usize },
}

/// Where the swing funnel reads the universe facts from; a trait so tests
/// can stand a fake in for Redis.
pub trait UniverseFactsSource {
    /// The facts for `symbols`, by symbol. A symbol without readable facts
    /// is absent; a hash that answers none of a non-empty request (expired
    /// or never written) is [`FactsError::Missing`], not an empty map.
    fn universe_facts(
        &self,
        symbols: &[String],
    ) -> impl Future<Output = Result<HashMap<String, UniverseFacts>, FactsError>> + Send;
}

/// The facts hash in Redis (`REDIS_URL`). Connects lazily, once per call
/// (a scan makes one), with connection and response timeouts, so a Redis
/// that is down costs the scan seconds, never the scan; nothing is held
/// between scans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedisFacts {
    pub url: String,
}

impl UniverseFactsSource for RedisFacts {
    /// One `HMGET` of [`FACTS_KEY`], read by `read_hmget`. Asked for no
    /// symbols, it answers an empty map without connecting.
    async fn universe_facts(
        &self,
        symbols: &[String],
    ) -> Result<HashMap<String, UniverseFacts>, FactsError> {
        if symbols.is_empty() {
            return Ok(HashMap::new());
        }
        let client = redis::Client::open(self.url.as_str())?;
        let config = redis::AsyncConnectionConfig::new()
            .set_connection_timeout(CONNECT_TIMEOUT)
            .set_response_timeout(RESPONSE_TIMEOUT);
        let mut conn = client
            .get_multiplexed_async_connection_with_config(&config)
            .await?;
        let values: Vec<Option<String>> = redis::cmd("HMGET")
            .arg(FACTS_KEY)
            .arg(symbols)
            .query_async(&mut conn)
            .await?;
        read_hmget(symbols, values)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    /// The shape `tools/universe-facts/src/cache.rs::value` writes (its own
    /// test pins the same object, and its pin test parses its output here).
    const MNR: &str = r#"{"as_of":"2026-10-16","exchange":"NYSE","asset_class":"UNIT","market_cap_usd":"1809717338.96","shares_outstanding":166948094,"cap_tier":"small","sic_code":"1311","adv20":"512345.5"}"#;

    /// What the writer writes when it could compute nothing but the venue.
    const BARE: &str = r#"{"as_of":"2026-10-16","exchange":"NYSE","asset_class":null,"market_cap_usd":null,"shares_outstanding":null,"cap_tier":null,"sic_code":null,"adv20":null}"#;

    fn bare(as_of: NaiveDate) -> UniverseFacts {
        UniverseFacts {
            as_of,
            exchange: Some("NYSE".into()),
            asset_class: None,
            market_cap_usd: None,
            shares_outstanding: None,
            cap_tier: None,
            sic_code: None,
            adv20: None,
        }
    }

    #[test]
    fn a_written_value_reads_back_every_fact() {
        assert_eq!(
            parse_fact(MNR),
            Some(UniverseFacts {
                as_of: d(2026, 10, 16),
                exchange: Some("NYSE".into()),
                asset_class: Some("UNIT".into()),
                market_cap_usd: Some(dec!(1809717338.96)),
                shares_outstanding: Some(166_948_094),
                cap_tier: Some("small".into()),
                sic_code: Some("1311".into()),
                adv20: Some(dec!(512345.5)),
            })
        );
    }

    /// A fact the writer could not compute is absent, never zero: no rule
    /// may drop a symbol on it.
    #[test]
    fn a_null_fact_is_absent_not_zero() {
        assert_eq!(parse_fact(BARE), Some(bare(d(2026, 10, 16))));
        // Left out entirely reads the same as null.
        assert_eq!(
            parse_fact(r#"{"as_of":"2026-10-16","exchange":"NYSE"}"#),
            Some(bare(d(2026, 10, 16)))
        );
    }

    /// The writer may add fields; the funnel must not break when it does.
    #[test]
    fn unknown_fields_are_ignored() {
        let more = r#"{"as_of":"2026-10-16","exchange":"NYSE","cap_tier":"mid","float":"123","halted":false}"#;
        let f = parse_fact(more).unwrap();
        assert_eq!(f.cap_tier.as_deref(), Some("mid"));
        assert_eq!(f.exchange.as_deref(), Some("NYSE"));
    }

    #[test]
    fn an_unreadable_value_is_absent() {
        assert_eq!(parse_fact("not json"), None);
        assert_eq!(parse_fact(""), None);
        assert_eq!(parse_fact(r#"{"cap_tier":"small"}"#), None, "no as_of");
        assert_eq!(parse_fact(r#"{"as_of":"yesterday"}"#), None);
        assert_eq!(parse_fact(r#"{"as_of":20261016}"#), None);
        assert_eq!(parse_fact(r#"["2026-10-16"]"#), None);
    }

    /// One fact of an unexpected shape is absent on its own; the symbol's
    /// other facts still read.
    #[test]
    fn a_fact_that_will_not_read_is_absent_alone() {
        let odd = r#"{"as_of":"2026-10-16","exchange":7,"asset_class":"","market_cap_usd":"lots","shares_outstanding":"166948094","cap_tier":["small"],"sic_code":{"code":"6770"},"adv20":"512345.5"}"#;
        assert_eq!(
            parse_fact(odd),
            Some(UniverseFacts {
                as_of: d(2026, 10, 16),
                exchange: None,
                asset_class: None,
                market_cap_usd: None,
                shares_outstanding: None,
                cap_tier: None,
                sic_code: None,
                adv20: Some(dec!(512345.5)),
            })
        );
        // Negative or fractional share counts are not counts.
        let f = parse_fact(r#"{"as_of":"2026-10-16","shares_outstanding":-5}"#).unwrap();
        assert_eq!(f.shares_outstanding, None);
        let f = parse_fact(r#"{"as_of":"2026-10-16","shares_outstanding":1.5}"#).unwrap();
        assert_eq!(f.shares_outstanding, None);
    }

    /// Money never passes through a float: a decimal sent as a JSON number
    /// is not read.
    #[test]
    fn a_decimal_is_read_only_from_a_string() {
        let f =
            parse_fact(r#"{"as_of":"2026-10-16","market_cap_usd":1809717338.96,"adv20":512345.5}"#)
                .unwrap();
        assert_eq!((f.market_cap_usd, f.adv20), (None, None));
    }

    /// `HMGET` answers one value per symbol asked, `nil` for a missing
    /// field: such a symbol is absent, as is one whose value will not read.
    #[test]
    fn hmget_values_map_to_their_symbols() {
        let symbols: Vec<String> = ["MNR", "GONE", "JUNK", "BARE"].map(String::from).to_vec();
        let values = vec![
            Some(MNR.to_string()),
            None,
            Some("{".to_string()),
            Some(BARE.to_string()),
        ];
        let got = facts_by_symbol(&symbols, values);
        let mut keys: Vec<&str> = got.keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(keys, ["BARE", "MNR"]);
        assert_eq!(got["MNR"], parse_fact(MNR).unwrap());
        assert_eq!(got["BARE"], bare(d(2026, 10, 16)));
    }

    /// A request whose every field answers nil is the hash missing, not a
    /// market without facts; one field found is an answer; no request is no
    /// answer and no error.
    #[test]
    fn a_hash_that_answers_no_symbol_is_missing() {
        let symbols: Vec<String> = ["MNR", "GONE", "JUNK", "BARE"].map(String::from).to_vec();
        // Expired or never written: every field nil.
        let err = read_hmget(&symbols, vec![None; 4]).unwrap_err();
        assert!(matches!(err, FactsError::Missing { asked: 4 }), "{err:?}");
        assert!(
            err.to_string().starts_with("universe facts unavailable"),
            "{err}"
        );
        // One symbol present: the hash is there, and the others are absent.
        let got = read_hmget(&symbols, vec![None, None, Some(MNR.to_string()), None]).unwrap();
        assert_eq!(
            got,
            HashMap::from([("JUNK".to_string(), parse_fact(MNR).unwrap())])
        );
        // A field that will not read is still a field: the hash is there.
        assert!(
            read_hmget(&symbols, vec![None, Some("{".into()), None, None])
                .unwrap()
                .is_empty()
        );
        // Asked for nothing: nothing, not an error (RedisFacts makes no call
        // at all then, `no_symbols_means_no_connection`).
        assert!(read_hmget(&[], Vec::new()).unwrap().is_empty());
    }

    /// Asked for nothing, the source answers nothing and never connects:
    /// not even the URL is read.
    #[tokio::test]
    async fn no_symbols_means_no_connection() {
        let nowhere = RedisFacts {
            url: "not a redis url".into(),
        };
        assert!(nowhere.universe_facts(&[]).await.unwrap().is_empty());
        // The same source asked for a symbol does read the URL, and fails.
        let err = nowhere
            .universe_facts(&["AAPL".to_string()])
            .await
            .unwrap_err();
        assert!(
            err.to_string().starts_with("universe facts unavailable"),
            "{err}"
        );
    }

    /// A Redis that is not there is an error the funnel fails open on, not
    /// a hang and not an empty answer.
    #[tokio::test]
    async fn an_unreachable_redis_is_an_error() {
        // Port 1 on loopback: nothing listens, so the connect is refused.
        let down = RedisFacts {
            url: "redis://127.0.0.1:1".into(),
        };
        let started = std::time::Instant::now();
        let err = down.universe_facts(&["AAPL".to_string()]).await;
        assert!(matches!(err, Err(FactsError::Redis(_))), "{err:?}");
        assert!(started.elapsed() < CONNECT_TIMEOUT + Duration::from_secs(1));
    }

    /// The real round trip: the writer's value under `FACTS_KEY`, read back
    /// with one `HMGET`.
    #[tokio::test]
    #[ignore = "requires FACTS_TEST_REDIS (a Redis URL)"]
    async fn reads_back_a_written_hash() {
        let url = std::env::var("FACTS_TEST_REDIS").expect("FACTS_TEST_REDIS");
        let client = redis::Client::open(url.as_str()).unwrap();
        let mut conn = client.get_multiplexed_async_connection().await.unwrap();
        redis::cmd("HSET")
            .arg(FACTS_KEY)
            .arg("MNR")
            .arg(MNR)
            .arg("BARE")
            .arg(BARE)
            .query_async::<()>(&mut conn)
            .await
            .unwrap();
        let symbols: Vec<String> = ["MNR", "BARE", "NOTHERE"].map(String::from).to_vec();
        let got = RedisFacts { url }.universe_facts(&symbols).await.unwrap();
        assert_eq!(got.len(), 2, "a symbol with no field is absent");
        assert_eq!(got["MNR"], parse_fact(MNR).unwrap());
        assert_eq!(got["BARE"], bare(d(2026, 10, 16)));
    }
}
