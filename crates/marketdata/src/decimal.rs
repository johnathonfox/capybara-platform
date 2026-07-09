//! Boundary decimal parsing. Vendors send money/qty as JSON numbers (data
//! streams) or quoted strings (order/REST). Either way we validate into a
//! `rust_decimal::Decimal` and re-emit its canonical string — never through
//! f64, so no float drift enters the wire (CLAUDE.md: money is never a float).

use rust_decimal::Decimal;
use serde_json::value::RawValue;
use thiserror::Error;

/// A raw JSON scalar was not a valid decimal.
#[derive(Debug, Error)]
#[error("invalid decimal {raw:?}: {source}")]
pub struct MoneyError {
    raw: String,
    #[source]
    source: rust_decimal::Error,
}

/// Parse a decimal from text, preserving scale (trailing zeros) and rejecting —
/// rather than silently rounding — anything beyond `Decimal`'s precision.
pub fn parse_decimal(text: &str) -> Result<Decimal, MoneyError> {
    Decimal::from_str_exact(text).map_err(|source| MoneyError {
        raw: text.to_string(),
        source,
    })
}

/// Convert a raw JSON scalar — a number token (`140.5`) or a quoted string
/// (`"140.50"`) — into a canonical decimal string. The raw text is taken
/// verbatim (via `RawValue`) so the value never passes through f64.
pub fn money_string(raw: &RawValue) -> Result<String, MoneyError> {
    let text = raw.get().trim_matches('"');
    parse_decimal(text).map(|d| d.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(json: &str) -> Box<RawValue> {
        RawValue::from_string(json.to_string()).unwrap()
    }

    #[test]
    fn number_token_becomes_canonical_string() {
        assert_eq!(money_string(&raw("140.5")).unwrap(), "140.5");
    }

    #[test]
    fn quoted_string_is_unquoted_and_preserves_scale() {
        assert_eq!(money_string(&raw("\"140.50\"")).unwrap(), "140.50");
    }

    #[test]
    fn small_crypto_size_keeps_all_digits() {
        assert_eq!(money_string(&raw("0.00012345")).unwrap(), "0.00012345");
    }

    #[test]
    fn integer_size_round_trips() {
        assert_eq!(money_string(&raw("10")).unwrap(), "10");
    }

    #[test]
    fn garbage_is_rejected_not_coerced() {
        assert!(money_string(&raw("\"not-a-number\"")).is_err());
    }
}
