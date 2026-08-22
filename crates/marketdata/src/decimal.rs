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

/// Parse a raw JSON scalar — a number token (`140.5`) or a quoted string
/// (`"140.50"`) — into a `Decimal`. The raw text is taken verbatim (via
/// `RawValue`) so the value never passes through f64.
///
/// [`money_string`] is this plus a canonical re-emit. Callers that need to
/// *compute* with the value — a gap, a spread — want the decimal itself;
/// re-parsing `money_string`'s output would be a second parse for nothing.
pub fn raw_decimal(raw: &RawValue) -> Result<Decimal, MoneyError> {
    parse_decimal(raw.get().trim_matches('"'))
}

/// Convert a raw JSON scalar into a canonical decimal string, never through
/// f64.
pub fn money_string(raw: &RawValue) -> Result<String, MoneyError> {
    raw_decimal(raw).map(|d| d.to_string())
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

    /// The reason this exists separately: a caller computing a gap needs the
    /// decimal, and the number token must not become an f64 on the way. A
    /// ~19-significant-digit value is the only kind that can catch that —
    /// real prices survive an f64 round trip and prove nothing.
    #[test]
    fn raw_decimal_keeps_precision_no_f64_could_hold() {
        let d = raw_decimal(&raw("1234567890123456789")).unwrap();
        assert_eq!(d.to_string(), "1234567890123456789");
    }

    #[test]
    fn garbage_is_rejected_not_coerced() {
        assert!(money_string(&raw("\"not-a-number\"")).is_err());
    }
}
