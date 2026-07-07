//! Strategy spec v0.1: the contract between the agent factory and the
//! deterministic world. Two gates, both strict: JSON Schema validation
//! (unknown fields rejected) and typed deserialization with
//! `deny_unknown_fields`. Cross-field semantics (sma fast < slow, timeframe
//! consistency) belong to spec-engine (phase 3), not here.
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// The strategy-spec JSON Schema, embedded from `contracts/schemas/`.
pub const SCHEMA_JSON: &str = include_str!("../../../contracts/schemas/strategy_spec.schema.json");

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StrategySpec {
    pub spec_version: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    pub universe: Universe,
    pub data: Vec<DataFeed>,
    pub signals: Vec<Signal>,
    pub entry: Entry,
    pub exit: Exit,
    pub sizing: Sizing,
    pub risk: Risk,
    pub schedule: Schedule,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Universe {
    Static(UniverseStatic),
    Screen(UniverseScreen),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UniverseStatic {
    pub asset_class: SpecAssetClass,
    pub symbols: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UniverseScreen {
    pub asset_class: SpecAssetClass,
    pub screen: Screen,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Screen {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_adv_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_price: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_symbols: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpecAssetClass {
    UsEquity,
    Crypto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DataFeed {
    #[serde(rename = "bars_1m")]
    Bars1m,
    #[serde(rename = "bars_1d")]
    Bars1d,
    #[serde(rename = "crypto_mid")]
    CryptoMid,
    #[serde(rename = "news_sentiment")]
    NewsSentiment,
    #[serde(rename = "earnings_calendar")]
    EarningsCalendar,
    #[serde(rename = "funding_rates")]
    FundingRates,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Signal {
    SmaCross {
        id: String,
        fast: u32,
        slow: u32,
    },
    RsiThreshold {
        id: String,
        period: u32,
        enter_below: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_above: Option<f64>,
    },
    ZscoreReversion {
        id: String,
        lookback_bars: u32,
        entry_z: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_z: Option<f64>,
    },
    NewsSentiment {
        id: String,
        min_score: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lookback_hours: Option<u32>,
    },
    FundingRateExtreme {
        id: String,
        threshold_bps: f64,
        direction: FundingDirection,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FundingDirection {
    LongCrowded,
    ShortCrowded,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub rule: EntryRule,
    pub order_type: OrderType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_offset_bps: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryRule {
    AllSignals,
    AnySignal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderType {
    Market,
    Limit,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Exit {
    pub stop_loss_pct: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub take_profit_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trailing_stop_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_stop_bars: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case", deny_unknown_fields)]
pub enum Sizing {
    FixedFraction {
        position_pct: f64,
    },
    VolTarget {
        annual_vol_target_pct: f64,
        max_position_pct: f64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Risk {
    pub max_positions: u32,
    pub max_gross_exposure: f64,
    pub daily_loss_kill_pct: f64,
    pub max_drawdown_kill_pct: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub venue_deviation_max_bps: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    pub evaluate: Evaluate,
    pub timeframe: Timeframe,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Evaluate {
    OnBarClose,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Timeframe {
    #[serde(rename = "1m")]
    M1,
    #[serde(rename = "5m")]
    M5,
    #[serde(rename = "15m")]
    M15,
    #[serde(rename = "1h")]
    H1,
    #[serde(rename = "1d")]
    D1,
}

#[derive(Debug, Error)]
pub enum SpecError {
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("schema validation failed: {0:?}")]
    Schema(Vec<String>),
}

fn validator() -> &'static jsonschema::Validator {
    static V: OnceLock<jsonschema::Validator> = OnceLock::new();
    V.get_or_init(|| {
        let schema: serde_json::Value =
            serde_json::from_str(SCHEMA_JSON).expect("strategy_spec.schema.json parses");
        jsonschema::validator_for(&schema).expect("strategy_spec.schema.json compiles")
    })
}

/// Validate a raw JSON value against the strategy-spec schema (strict: unknown
/// fields rejected). Returns every error message on failure.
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

/// Validate against the schema, then deserialize into the strict typed form.
/// Both gates must pass — the schema is authoritative, the typed layer is
/// belt-and-suspenders.
pub fn parse_and_validate(json: &str) -> Result<StrategySpec, SpecError> {
    let value: serde_json::Value = serde_json::from_str(json)?;
    validate_json(&value).map_err(SpecError::Schema)?;
    Ok(serde_json::from_value(value)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../../../contracts/schemas/examples/btc-reversion-v1.json");

    #[test]
    fn example_validates_and_parses() {
        let spec = parse_and_validate(EXAMPLE).expect("example is valid");
        assert_eq!(spec.spec_version, "0.1");
        assert_eq!(spec.id, "btc-reversion-v1");
        assert_eq!(spec.signals.len(), 2);
        assert!(matches!(spec.universe, Universe::Static(_)));
        assert!(matches!(spec.sizing, Sizing::VolTarget { .. }));
    }

    #[test]
    fn round_trips_through_typed_form() {
        let spec = parse_and_validate(EXAMPLE).unwrap();
        let reserialized = serde_json::to_string(&spec).unwrap();
        validate_json(&serde_json::from_str(&reserialized).unwrap())
            .expect("reserialized spec still passes the schema");
        assert_eq!(spec, parse_and_validate(&reserialized).unwrap());
    }

    #[test]
    fn unknown_field_rejected_by_schema() {
        let bad = EXAMPLE.replacen(
            "\"spec_version\": \"0.1\",",
            "\"spec_version\": \"0.1\", \"rogue\": 1,",
            1,
        );
        assert!(validate_json(&serde_json::from_str(&bad).unwrap()).is_err());
    }

    #[test]
    fn missing_required_risk_rejected() {
        let mut obj = serde_json::from_str::<serde_json::Value>(EXAMPLE)
            .unwrap()
            .as_object()
            .unwrap()
            .clone();
        obj.remove("risk");
        assert!(validate_json(&serde_json::Value::Object(obj)).is_err());
    }

    #[test]
    fn typed_layer_also_denies_unknown_fields() {
        let bad = EXAMPLE.replacen(
            "\"id\": \"btc-reversion-v1\",",
            "\"id\": \"btc-reversion-v1\", \"rogue\": 1,",
            1,
        );
        let value: serde_json::Value = serde_json::from_str(&bad).unwrap();
        assert!(serde_json::from_value::<StrategySpec>(value).is_err());
    }
}
