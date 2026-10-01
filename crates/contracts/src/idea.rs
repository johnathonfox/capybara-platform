//! Trade idea v0.1: the strict final output of the trade-idea committee
//! (DECISIONS 21), mirroring `contracts/schemas/trade_idea_v0.1.schema.json`.
//!
//! Parsing is two gates, like strategy specs: the JSON Schema is
//! authoritative, and these `deny_unknown_fields` types are the second check.
//! Nothing here is trusted — `crates/trade-idea` recomputes every derived
//! number from the levels. An idea is never an order.
#[cfg(feature = "validation")]
use std::sync::OnceLock;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// The trade-idea JSON Schema, embedded from `contracts/schemas/`.
pub const SCHEMA_JSON: &str =
    include_str!("../../../contracts/schemas/trade_idea_v0.1.schema.json");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Long,
    Short,
}

/// The committee's final rating. `Hold` means "no trade".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Rating {
    Buy,
    Overweight,
    Hold,
    Underweight,
    Sell,
}

impl Rating {
    /// The side a rating implies, or `None` for `Hold`.
    pub fn direction(self) -> Option<Direction> {
        match self {
            Rating::Buy | Rating::Overweight => Some(Direction::Long),
            Rating::Underweight | Rating::Sell => Some(Direction::Short),
            Rating::Hold => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    Low,
    Medium,
    High,
}

/// What the model CLAIMED. Kept only to be compared with the recomputed
/// value; never used for a decision.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatedIdeaMetrics {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk_reward: Option<Decimal>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TradeIdea {
    pub idea_version: String,
    /// Alpaca us_equity symbol (`NVDA`, `BRK.B`).
    pub symbol: String,
    pub direction: Direction,
    pub rating: Rating,
    pub confidence: Confidence,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<Decimal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<Decimal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<Decimal>,
    pub horizon_days: u8,
    pub rationale: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_risks: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invalidation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stated_metrics: Option<StatedIdeaMetrics>,
}

#[derive(Debug, Error)]
pub enum IdeaError {
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("schema validation failed: {0:?}")]
    Schema(Vec<String>),
}

#[cfg(feature = "validation")]
fn validator() -> &'static jsonschema::Validator {
    static V: OnceLock<jsonschema::Validator> = OnceLock::new();
    V.get_or_init(|| {
        let schema: serde_json::Value =
            serde_json::from_str(SCHEMA_JSON).expect("trade_idea_v0.1.schema.json parses");
        jsonschema::validator_for(&schema).expect("trade_idea_v0.1.schema.json compiles")
    })
}

/// Validate a raw JSON value against the trade-idea schema. Returns every
/// error message on failure.
#[cfg(feature = "validation")]
pub fn validate_json(instance: &serde_json::Value) -> Result<(), Vec<String>> {
    let errors: Vec<String> = validator()
        .iter_errors(instance)
        .map(|e| e.to_string())
        .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Schema, then the strict typed form. Both must pass.
#[cfg(feature = "validation")]
pub fn parse_and_validate(json: &str) -> Result<TradeIdea, IdeaError> {
    let value: serde_json::Value = serde_json::from_str(json)?;
    validate_json(&value).map_err(IdeaError::Schema)?;
    Ok(serde_json::from_value(value)?)
}

#[cfg(all(test, feature = "validation"))]
mod tests {
    use super::*;
    use std::str::FromStr;

    const LONG: &str =
        include_str!("../../../contracts/schemas/examples/trade_idea/long-breakout.json");
    const HOLD: &str = include_str!("../../../contracts/schemas/examples/trade_idea/hold.json");

    #[test]
    fn examples_parse_through_both_gates() {
        let idea = parse_and_validate(LONG).unwrap();
        assert_eq!(idea.symbol, "NVDA");
        assert_eq!(idea.rating, Rating::Buy);
        assert_eq!(idea.entry, Some(Decimal::from_str("182.50").unwrap()));
        assert_eq!(
            idea.stated_metrics.unwrap().risk_reward,
            Some(Decimal::from_str("1.92").unwrap())
        );
        let hold = parse_and_validate(HOLD).unwrap();
        assert_eq!(hold.rating, Rating::Hold);
        assert!(hold.entry.is_none());
    }

    fn mutate(f: impl FnOnce(&mut serde_json::Value)) -> serde_json::Value {
        let mut v: serde_json::Value = serde_json::from_str(LONG).unwrap();
        f(&mut v);
        v
    }

    #[test]
    fn unknown_fields_are_rejected_by_both_gates() {
        let v = mutate(|v| {
            v["leverage"] = "3".into();
        });
        assert!(validate_json(&v).is_err());
        assert!(serde_json::from_value::<TradeIdea>(v).is_err());
        let v = mutate(|v| {
            v["stated_metrics"]["sharpe"] = "9".into();
        });
        assert!(validate_json(&v).is_err());
        assert!(serde_json::from_value::<TradeIdea>(v).is_err());
    }

    #[test]
    fn non_hold_without_levels_is_rejected() {
        let v = mutate(|v| {
            v.as_object_mut().unwrap().remove("stop");
        });
        assert!(validate_json(&v).is_err());
    }

    #[test]
    fn numeric_prices_and_bad_symbols_are_rejected() {
        assert!(validate_json(&mutate(|v| v["entry"] = serde_json::json!(182.5))).is_err());
        assert!(validate_json(&mutate(|v| v["entry"] = "-1".into())).is_err());
        for bad in ["nvda", "BTC/USD", "A..B", "ABCDEFGHIJK", ""] {
            assert!(
                validate_json(&mutate(|v| v["symbol"] = bad.into())).is_err(),
                "{bad:?}"
            );
        }
        assert!(validate_json(&mutate(|v| v["symbol"] = "BRK.B".into())).is_ok());
    }

    #[test]
    fn horizon_and_text_lengths_are_bounded() {
        assert!(validate_json(&mutate(|v| v["horizon_days"] = 0.into())).is_err());
        assert!(validate_json(&mutate(|v| v["horizon_days"] = 21.into())).is_err());
        assert!(validate_json(&mutate(|v| v["rationale"] = "x".repeat(1201).into())).is_err());
        assert!(validate_json(&mutate(|v| v["rationale"] = "".into())).is_err());
        let six = serde_json::json!(["a", "b", "c", "d", "e", "f"]);
        assert!(validate_json(&mutate(|v| v["key_risks"] = six)).is_err());
    }

    #[test]
    fn rating_implies_direction() {
        assert_eq!(Rating::Buy.direction(), Some(Direction::Long));
        assert_eq!(Rating::Overweight.direction(), Some(Direction::Long));
        assert_eq!(Rating::Sell.direction(), Some(Direction::Short));
        assert_eq!(Rating::Underweight.direction(), Some(Direction::Short));
        assert_eq!(Rating::Hold.direction(), None);
    }

    #[test]
    fn round_trips_as_decimal_strings() {
        let idea = parse_and_validate(LONG).unwrap();
        let out = serde_json::to_value(&idea).unwrap();
        assert_eq!(out["entry"], "182.50");
        assert!(validate_json(&out).is_ok());
    }
}
