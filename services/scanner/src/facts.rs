//! The nightly universe facts (#226), read from Redis for the rows a board
//! shows (#231).
//!
//! `tools/universe-facts` writes the hash `facts:universe` once a weekday
//! evening: one field per symbol, each value a small JSON object. The scanner
//! reads only what it shows, about 300 fields with one `HMGET`, and stays
//! database-free. The hash carries a 5-day TTL, so if the job stops running
//! the facts read as absent rather than quietly ageing.
//!
//! The board reads `as_of`, `adv20` and, for the filter bar (operator
//! 2026-12-07), `market_cap_usd`, `cap_tier` and `sic_code`. The value is our own format, so
//! fields this reader does not know are ignored: the writer may add one
//! without breaking the board. universe-facts' tests write a value with their
//! own code and read it back with [`parse_fact`].

use std::collections::HashMap;
use std::str::FromStr;

use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::Deserialize;

/// The hash universe-facts publishes (`tools/universe-facts/src/cache.rs`,
/// whose tests pin that the two names agree).
pub const FACTS_KEY: &str = "facts:universe";

/// What the board uses from one symbol's facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UniverseFact {
    /// The session the facts were computed to.
    pub as_of: NaiveDate,
    /// Mean daily volume over the 20 sessions ending `as_of`. `None` when the
    /// symbol did not print in all 20, never zero for "unknown".
    pub adv20: Option<Decimal>,
    /// Market cap in dollars at `as_of`'s close, as the vendor sent it.
    pub market_cap_usd: Option<Decimal>,
    /// `nano` / `micro` / `small` / `mid` / `large` (universe-facts'
    /// `CapTier`: under $50M, $300M, $2B, $10B, and above).
    pub cap_tier: Option<String>,
    /// The four-digit SIC code.
    pub sic_code: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Raw {
    as_of: String,
    #[serde(default)]
    adv20: Option<String>,
    #[serde(default)]
    market_cap_usd: Option<String>,
    #[serde(default)]
    cap_tier: Option<String>,
    #[serde(default)]
    sic_code: Option<String>,
}

/// One field's value, or `None` when it is not one we can read. A value we
/// cannot read is treated as absent facts, not as an error that costs the
/// board: the volume column is a nicety next to the move.
pub fn parse_fact(json: &str) -> Option<UniverseFact> {
    let raw: Raw = serde_json::from_str(json).ok()?;
    let as_of = NaiveDate::from_str(&raw.as_of).ok()?;
    // An adv20 that will not parse is absent, not zero.
    let adv20 = raw.adv20.and_then(|s| Decimal::from_str(&s).ok());
    let market_cap_usd = raw.market_cap_usd.and_then(|s| Decimal::from_str(&s).ok());
    Some(UniverseFact {
        as_of,
        adv20,
        market_cap_usd,
        cap_tier: raw.cap_tier,
        sic_code: raw.sic_code,
    })
}

/// The facts for `symbols`, one `HMGET`. A symbol with no field (or an
/// unreadable one) is absent from the map. An expired or never-written hash
/// answers an empty map, not an error.
pub async fn read_facts(
    conn: &mut redis::aio::MultiplexedConnection,
    symbols: &[String],
) -> redis::RedisResult<HashMap<String, UniverseFact>> {
    let mut out = HashMap::new();
    if symbols.is_empty() {
        return Ok(out);
    }
    let values: Vec<Option<String>> = redis::cmd("HMGET")
        .arg(FACTS_KEY)
        .arg(symbols)
        .query_async(conn)
        .await?;
    for (symbol, value) in symbols.iter().zip(values) {
        if let Some(fact) = value.as_deref().and_then(parse_fact) {
            out.insert(symbol.clone(), fact);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    /// The shape `tools/universe-facts/src/cache.rs::value` writes (its own
    /// test pins the same object).
    const MNR: &str = r#"{"as_of":"2026-10-16","exchange":"NYSE","asset_class":"UNIT","market_cap_usd":"1809717338.96","shares_outstanding":166948094,"cap_tier":"small","sic_code":"1311","adv20":"512345.5"}"#;

    #[test]
    fn a_written_value_reads_back_its_session_and_adv20() {
        assert_eq!(
            parse_fact(MNR),
            Some(UniverseFact {
                as_of: NaiveDate::from_ymd_opt(2026, 10, 16).unwrap(),
                adv20: Some(dec!(512345.5)),
                market_cap_usd: Some(dec!(1809717338.96)),
                cap_tier: Some("small".into()),
                sic_code: Some("1311".into()),
            })
        );
    }

    /// A symbol that did not print in all 20 sessions has no ADV20. It must
    /// read as absent, so no ratio is computed against it.
    #[test]
    fn a_null_adv20_is_absent_not_zero() {
        let bare = r#"{"as_of":"2026-10-16","exchange":"NYSE","asset_class":null,"market_cap_usd":null,"shares_outstanding":null,"cap_tier":null,"sic_code":null,"adv20":null}"#;

        let f = parse_fact(bare).unwrap();
        assert_eq!(f.adv20, None);
        assert_eq!(f.market_cap_usd, None);
        assert_eq!(f.cap_tier, None);
        assert_eq!(f.sic_code, None);
    }

    /// The writer may add fields; the board must not break when it does.
    #[test]
    fn unknown_fields_are_ignored() {
        let more = r#"{"as_of":"2026-10-16","adv20":"10","float":"123","halted":false}"#;

        assert_eq!(parse_fact(more).unwrap().adv20, Some(dec!(10)));
    }

    #[test]
    fn an_unreadable_value_is_absent() {
        assert_eq!(parse_fact("not json"), None);
        assert_eq!(parse_fact(r#"{"adv20":"10"}"#), None, "no as_of");
        assert_eq!(parse_fact(r#"{"as_of":"yesterday","adv20":"10"}"#), None);
        let bad_adv = r#"{"as_of":"2026-10-16","adv20":"lots"}"#;
        assert_eq!(parse_fact(bad_adv).unwrap().adv20, None);
    }
}
