//! Strategy spec v0.1: the contract between the agent factory and the
//! deterministic world. Two gates, both strict: JSON Schema validation
//! (unknown fields rejected) and typed deserialization with
//! `deny_unknown_fields`. Cross-field semantics (sma fast < slow, timeframe
//! consistency) belong to spec-engine (phase 3), not here.
#[cfg(feature = "validation")]
use std::sync::OnceLock;

use rust_decimal::Decimal;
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
    /// ATR-multiple exits (SOXL desk D2, additive to v0.2 like `side`). Each
    /// multiple measures its leg as `multiple × ATR` from the decision close,
    /// and its percent twin stays the hard outer bound: the leg used is the
    /// NEARER of the two. Absent → every leg is its percent, as before. The
    /// v0.1 schema has no such field, so a v0.1 spec can never carry one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub atr: Option<AtrExit>,
}

/// The ATR block of [`Exit`]. Every multiple is optional; each one set needs
/// its percent twin set too (`stop_loss_pct` always is), which
/// `spec_engine::Interpreter::new` enforces.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AtrExit {
    /// Wilder ATR period, in the spec's own timeframe bars.
    #[serde(default = "default_atr_period")]
    pub period: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_loss_mult: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub take_profit_mult: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trailing_stop_mult: Option<f64>,
}

fn default_atr_period() -> u32 {
    14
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
    /// Which sessions this strategy acts in. Absent means `Regular`, so every
    /// spec written before this field existed keeps its exact meaning — and
    /// keeps it *explicitly* rather than by omission.
    #[serde(default)]
    pub sessions: Sessions,
}

/// The sessions a strategy trades. US equities only; crypto has none and
/// ignores this.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sessions {
    /// 09:30–16:00 ET. The default, and the only one that can currently be
    /// activated: bots place market orders, and the broker requires a limit
    /// for an extended-hours order (see backlog `F-3`).
    #[default]
    Regular,
    /// 04:00–20:00 ET — pre-market and after-hours included. Authorable and
    /// judgeable today; **not activatable** until bot-runtime can place limit
    /// orders. `strategy_registry` refuses to activate one, by name.
    Extended,
}

impl AnySpec {
    /// Which sessions this spec trades, or `None` when its universe has no
    /// single US-equity asset class — crypto (which has no session) or a
    /// screen (which has no one class to read).
    ///
    /// **One place, deliberately.** Four call sites decide which bars a spec
    /// acts on: the promotion gate, the factory's pre-gate backtest,
    /// `bot-runtime`'s live loop and the backtester CLI. They must agree
    /// exactly — a backtest and a live loop disagreeing about when a strategy
    /// may act is the bug class `common::session` exists to prevent — so the
    /// reading of asset class and `schedule.sessions` happens here and the
    /// sites only map the answer.
    pub fn equity_sessions(&self) -> Option<Sessions> {
        let (universe, schedule) = match self {
            AnySpec::V1(v1) => (&v1.universe, &v1.schedule),
            AnySpec::V2(v2) => match &v2.kind {
                Kind::SignalBased(body) => (&body.universe, &body.schedule),
                Kind::Dca(dca) => (&dca.universe, &dca.schedule),
            },
        };
        match universe {
            Universe::Static(u) if u.asset_class == SpecAssetClass::UsEquity => {
                Some(schedule.sessions)
            }
            _ => None,
        }
    }

    /// Whether this spec trades US equities (rather than crypto).
    ///
    /// The distinction is not cosmetic: Alpaca charges **no commission on US
    /// equities** and ~25bps on crypto, so one global fee knob over-penalises
    /// every equity strategy by ~50bps a round trip. Measured 2026-08-18 on
    /// `soxs-intraday-mean-reversion` v3 — the modelled fee alone eroded equity
    /// until the drawdown kill halted it in month seven of a three-year window,
    /// turning a roughly break-even strategy into a -4.34 Sharpe corpse.
    ///
    /// A screen universe has no single asset class, so it reads as not-equity
    /// and takes the baseline. The backtester refuses a screen universe anyway.
    pub fn is_us_equity(&self) -> bool {
        matches!(self.universe(), Universe::Static(u) if u.asset_class == SpecAssetClass::UsEquity)
    }

    /// What this spec trades, whichever version and kind it is.
    pub fn universe(&self) -> &Universe {
        match self {
            AnySpec::V1(v1) => &v1.universe,
            AnySpec::V2(v2) => match &v2.kind {
                Kind::SignalBased(body) => &body.universe,
                Kind::Dca(dca) => &dca.universe,
            },
        }
    }

    /// The position side this spec takes.
    ///
    /// v0.1 carries no `side` field and DCA accumulates, so both are long by
    /// construction rather than by default — there is no wire value that could
    /// make either of them short.
    pub fn side(&self) -> SpecSide {
        match self {
            AnySpec::V1(_) => SpecSide::Long,
            AnySpec::V2(v2) => match &v2.kind {
                Kind::SignalBased(body) => body.side,
                Kind::Dca(_) => SpecSide::Long,
            },
        }
    }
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

#[cfg(feature = "validation")]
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

/// Validate against the schema, then deserialize into the strict typed form.
/// Both gates must pass — the schema is authoritative, the typed layer is
/// belt-and-suspenders.
#[cfg(feature = "validation")]
pub fn parse_and_validate(json: &str) -> Result<StrategySpec, SpecError> {
    let value: serde_json::Value = serde_json::from_str(json)?;
    validate_json(&value).map_err(SpecError::Schema)?;
    Ok(serde_json::from_value(value)?)
}

/// The v0.2 strategy-spec JSON Schema, embedded from `contracts/schemas/`. v0.1's
/// `SCHEMA_JSON`/`StrategySpec`/`parse_and_validate` above are untouched — this is an
/// ADDITIVE schema+type beside them (principle #3).
pub const SCHEMA_V2_JSON: &str =
    include_str!("../../../contracts/schemas/strategy_spec_v0.2.schema.json");

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StrategySpecV2 {
    pub spec_version: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(flatten)]
    pub kind: Kind,
}

/// Internally-tagged on `kind`; flattened into `StrategySpecV2` above. Strictness
/// note: see the module-level design note in the plan — `deny_unknown_fields` lives
/// on `SignalBasedBody`/`DcaSpec`, not here (flatten + deny_unknown_fields cannot
/// combine on the same struct).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Kind {
    SignalBased(SignalBasedBody),
    Dca(DcaSpec),
}

/// The exact v0.1 body (`universe`..`schedule`), reusing the shared sub-structs.
/// Semantically identical to a v0.1 `StrategySpec` minus `spec_version`/`id`/`name`/
/// `notes` (those live on the enclosing `StrategySpecV2`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignalBasedBody {
    pub universe: Universe,
    pub data: Vec<DataFeed>,
    pub signals: Vec<Signal>,
    pub entry: Entry,
    pub exit: Exit,
    pub sizing: Sizing,
    pub risk: Risk,
    pub schedule: Schedule,
    /// Position side, additive in v0.2 (design doc: short-trading-design.md).
    /// Optional on the wire; defaults to `Long` so every pre-existing spec
    /// (no `side` key) parses unchanged.
    #[serde(default)]
    pub side: SpecSide,
}

/// `long` | `short`, default `long`. Additive-only field on `signal_based`
/// specs — mirrors `SpecAssetClass`'s serde style (plain enum, snake_case).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpecSide {
    #[default]
    Long,
    Short,
}

/// Dollar-cost-averaging body. `universe` reuses the shared v0.1 `Universe` enum
/// (Static|Screen) at the Rust-type level even though the JSON Schema narrows DCA to
/// a single-symbol `Static` universe — spec-engine's `DcaInterpreter::new` (Task 4)
/// defensively re-checks "exactly one Static symbol" at construction, the same way
/// `Interpreter::new` re-checks cross-field semantics the schema deliberately leaves
/// out. `buy_amount`/`max_invested` are `Decimal` directly (not `String`): uses
/// `rust_decimal::serde::{str,str_option}` to enforce string-only serialization
/// and reject numeric JSON (cardinal principle: "money is never a float").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DcaSpec {
    pub universe: Universe,
    #[serde(with = "rust_decimal::serde::str")]
    pub buy_amount: Decimal,
    pub cadence: Cadence,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_buys: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub max_invested: Option<Decimal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub take_profit_pct: Option<f64>,
    pub risk: Risk,
    pub schedule: Schedule,
}

/// `"daily"` / `"weekly"` (a bare string) or `{"every_n_bars": <u32>}` (an object).
/// Untagged: serde picks whichever variant structurally matches the JSON value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Cadence {
    Named(CadenceNamed),
    EveryNBars { every_n_bars: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CadenceNamed {
    Daily,
    Weekly,
}

/// One entry point over both spec versions, dispatched on `spec_version`.
/// `parse_and_validate` (v0.1-typed) stays for back-compat call sites.
#[derive(Debug, Clone, PartialEq)]
pub enum AnySpec {
    V1(StrategySpec),
    V2(StrategySpecV2),
}

#[cfg(feature = "validation")]
fn validator_v2() -> &'static jsonschema::Validator {
    static V: OnceLock<jsonschema::Validator> = OnceLock::new();
    V.get_or_init(|| {
        let schema: serde_json::Value =
            serde_json::from_str(SCHEMA_V2_JSON).expect("strategy_spec_v0.2.schema.json parses");
        jsonschema::validator_for(&schema).expect("strategy_spec_v0.2.schema.json compiles")
    })
}

/// Validate a raw JSON value against the v0.2 schema. Mirrors `validate_json` above.
#[cfg(feature = "validation")]
pub fn validate_json_v2(instance: &serde_json::Value) -> Result<(), Vec<String>> {
    let errors: Vec<String> = validator_v2()
        .iter_errors(instance)
        .map(|e| e.to_string())
        .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Parse+validate a spec of either version, dispatched on `spec_version`. `"0.1"` ->
/// validate vs the v0.1 schema -> `AnySpec::V1`; `"0.2"` -> validate vs the v0.2
/// schema -> `AnySpec::V2`; anything else (missing/unrecognized) is a `SpecError`.
#[cfg(feature = "validation")]
pub fn parse_any(json: &str) -> Result<AnySpec, SpecError> {
    let value: serde_json::Value = serde_json::from_str(json)?;
    let spec_version = value
        .get("spec_version")
        .and_then(|v| v.as_str())
        .ok_or_else(|| SpecError::Schema(vec!["missing spec_version".to_string()]))?;
    match spec_version {
        "0.1" => {
            validate_json(&value).map_err(SpecError::Schema)?;
            Ok(AnySpec::V1(serde_json::from_value(value)?))
        }
        "0.2" => {
            validate_json_v2(&value).map_err(SpecError::Schema)?;
            Ok(AnySpec::V2(serde_json::from_value(value)?))
        }
        other => Err(SpecError::Schema(vec![format!(
            "unsupported spec_version: {other}"
        )])),
    }
}

#[cfg(all(test, feature = "validation"))]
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

#[cfg(all(test, feature = "validation"))]
mod v2_tests {
    use super::*;

    const DCA_EXAMPLE: &str =
        include_str!("../../../contracts/schemas/examples/v0.2/dca-btc-v1.json");
    const SIGNAL_BASED_V2_EXAMPLE: &str = include_str!(
        "../../../contracts/schemas/examples/v0.2/signal-based-v0.2-btc-reversion.json"
    );
    const SHORT_SPY_EXAMPLE: &str =
        include_str!("../../../contracts/schemas/examples/v0.2/short-spy-trend.json");

    #[test]
    fn dca_example_validates_and_parses() {
        let spec = match parse_any(DCA_EXAMPLE).expect("dca example is valid") {
            AnySpec::V2(s) => s,
            AnySpec::V1(_) => panic!("expected V2"),
        };
        assert_eq!(spec.spec_version, "0.2");
        assert_eq!(spec.id, "dca-btc-v1");
        match spec.kind {
            Kind::Dca(dca) => {
                assert_eq!(dca.buy_amount, Decimal::new(10000, 2)); // "100.00"
                assert_eq!(dca.cadence, Cadence::EveryNBars { every_n_bars: 7 });
                assert_eq!(dca.max_buys, Some(52));
                assert_eq!(dca.max_invested, Some(Decimal::new(520000, 2))); // "5200.00"
                assert_eq!(dca.take_profit_pct, Some(50.0));
                match &dca.universe {
                    Universe::Static(u) => assert_eq!(u.symbols, vec!["BTC-USD.X".to_string()]),
                    Universe::Screen(_) => panic!("expected Static"),
                }
            }
            Kind::SignalBased(_) => panic!("expected Dca"),
        }
    }

    #[test]
    fn signal_based_v2_example_validates_and_parses() {
        let spec = match parse_any(SIGNAL_BASED_V2_EXAMPLE).expect("example is valid") {
            AnySpec::V2(s) => s,
            AnySpec::V1(_) => panic!("expected V2"),
        };
        assert_eq!(spec.spec_version, "0.2");
        assert_eq!(spec.id, "btc-reversion-v2");
        match spec.kind {
            Kind::SignalBased(body) => {
                assert_eq!(body.signals.len(), 2);
                assert!(matches!(body.universe, Universe::Static(_)));
                assert!(matches!(body.sizing, Sizing::VolTarget { .. }));
                assert_eq!(body.side, SpecSide::Long);
            }
            Kind::Dca(_) => panic!("expected SignalBased"),
        }
    }

    #[test]
    fn short_side_example_validates_and_parses() {
        let spec = match parse_any(SHORT_SPY_EXAMPLE).expect("short example is valid") {
            AnySpec::V2(s) => s,
            AnySpec::V1(_) => panic!("expected V2"),
        };
        assert_eq!(spec.id, "short-spy-trend");
        match spec.kind {
            Kind::SignalBased(body) => {
                assert_eq!(body.side, SpecSide::Short);
            }
            Kind::Dca(_) => panic!("expected SignalBased"),
        }
    }

    const ATR_EXITS_EXAMPLE: &str =
        include_str!("../../../contracts/schemas/examples/v0.2/atr-exits-aapl-trend.json");

    fn atr_example_exit() -> Exit {
        match parse_any(ATR_EXITS_EXAMPLE).expect("ATR example is valid") {
            AnySpec::V2(StrategySpecV2 {
                kind: Kind::SignalBased(body),
                ..
            }) => body.exit,
            other => panic!("expected a signal_based v0.2 spec, got {other:?}"),
        }
    }

    /// D2: ATR-multiple exits are an additive v0.2 field, like `side`.
    #[test]
    fn atr_exits_example_validates_and_parses() {
        let exit = atr_example_exit();
        assert_eq!(
            exit.atr,
            Some(AtrExit {
                period: 14,
                stop_loss_mult: Some(1.5),
                take_profit_mult: Some(3.0),
                trailing_stop_mult: Some(2.0),
            })
        );
        assert_eq!(exit.stop_loss_pct, 4.0);
    }

    #[test]
    fn atr_period_defaults_to_14() {
        let json = ATR_EXITS_EXAMPLE.replacen("\"period\": 14,", "", 1);
        assert_ne!(json, ATR_EXITS_EXAMPLE, "the example names its period");
        match parse_any(&json).expect("period is optional") {
            AnySpec::V2(StrategySpecV2 {
                kind: Kind::SignalBased(body),
                ..
            }) => assert_eq!(body.exit.atr.map(|a| a.period), Some(14)),
            other => panic!("{other:?}"),
        }
    }

    /// A spec without `exit.atr` serializes exactly as before: no `atr` key.
    #[test]
    fn an_exit_without_atr_serializes_without_the_key() {
        let mut exit = atr_example_exit();
        exit.atr = None;
        let json = serde_json::to_value(&exit).unwrap();
        assert!(json.get("atr").is_none(), "{json}");
    }

    #[test]
    fn an_atr_target_without_its_percent_bound_is_rejected() {
        let bad = ATR_EXITS_EXAMPLE.replacen("\"take_profit_pct\": 10,", "", 1);
        assert_ne!(bad, ATR_EXITS_EXAMPLE);
        assert!(parse_any(&bad).is_err());
    }

    #[test]
    fn an_atr_trailing_stop_without_its_percent_bound_is_rejected() {
        let bad = ATR_EXITS_EXAMPLE.replacen("\"trailing_stop_pct\": 6,", "", 1);
        assert_ne!(bad, ATR_EXITS_EXAMPLE);
        assert!(parse_any(&bad).is_err());
    }

    #[test]
    fn an_empty_or_unknown_atr_block_is_rejected() {
        let mut v: serde_json::Value = serde_json::from_str(ATR_EXITS_EXAMPLE).unwrap();
        v["exit"]["atr"] = serde_json::json!({ "period": 14 });
        assert!(parse_any(&v.to_string()).is_err(), "no multiple set");
        v["exit"]["atr"] = serde_json::json!({ "stop_loss_mult": 1.5, "rogue": 1 });
        assert!(parse_any(&v.to_string()).is_err(), "unknown key");
        v["exit"]["atr"] = serde_json::json!({ "stop_loss_mult": 0 });
        assert!(parse_any(&v.to_string()).is_err(), "zero multiple");
    }

    /// v0.1 is frozen: its schema has no `atr`, and validation runs before the
    /// shared `Exit` struct ever sees the field.
    #[test]
    fn a_v1_spec_cannot_carry_atr_exits() {
        const V1_EXAMPLE: &str =
            include_str!("../../../contracts/schemas/examples/btc-reversion-v1.json");
        let mut v: serde_json::Value = serde_json::from_str(V1_EXAMPLE).unwrap();
        v["exit"]["atr"] = serde_json::json!({ "stop_loss_mult": 1.5 });
        assert!(parse_any(&v.to_string()).is_err());
    }

    #[test]
    fn invalid_side_value_rejected() {
        let bad = SHORT_SPY_EXAMPLE.replacen("\"side\": \"short\",", "\"side\": \"sideways\",", 1);
        assert!(parse_any(&bad).is_err());
    }

    #[test]
    fn v1_spec_still_parses_via_parse_and_validate_unchanged() {
        const V1_EXAMPLE: &str =
            include_str!("../../../contracts/schemas/examples/btc-reversion-v1.json");
        let spec = parse_and_validate(V1_EXAMPLE).expect("v0.1 example still parses");
        assert_eq!(spec.spec_version, "0.1");
    }

    #[test]
    fn parse_any_dispatches_v1_and_v2_by_spec_version() {
        const V1_EXAMPLE: &str =
            include_str!("../../../contracts/schemas/examples/btc-reversion-v1.json");
        assert!(matches!(parse_any(V1_EXAMPLE).unwrap(), AnySpec::V1(_)));
        assert!(matches!(parse_any(DCA_EXAMPLE).unwrap(), AnySpec::V2(_)));
    }

    #[test]
    fn parse_any_rejects_an_unsupported_spec_version() {
        let bad = DCA_EXAMPLE.replacen(
            "\"spec_version\": \"0.2\",",
            "\"spec_version\": \"9.9\",",
            1,
        );
        assert!(parse_any(&bad).is_err());
    }

    #[test]
    fn unknown_kind_is_rejected() {
        let bad = DCA_EXAMPLE.replacen("\"kind\": \"dca\",", "\"kind\": \"grid\",", 1);
        assert!(parse_any(&bad).is_err());
    }

    #[test]
    fn unknown_field_in_dca_body_is_rejected() {
        let bad = DCA_EXAMPLE.replacen(
            "\"buy_amount\": \"100.00\",",
            "\"buy_amount\": \"100.00\", \"rogue\": 1,",
            1,
        );
        assert!(parse_any(&bad).is_err());
    }

    #[test]
    fn cadence_daily_and_weekly_string_forms_also_parse() {
        for (literal, expected) in [
            ("\"daily\"", Cadence::Named(CadenceNamed::Daily)),
            ("\"weekly\"", Cadence::Named(CadenceNamed::Weekly)),
        ] {
            let json = DCA_EXAMPLE.replacen("{ \"every_n_bars\": 7 }", literal, 1);
            let spec = match parse_any(&json).unwrap() {
                AnySpec::V2(s) => s,
                AnySpec::V1(_) => panic!("expected V2"),
            };
            match spec.kind {
                Kind::Dca(dca) => assert_eq!(dca.cadence, expected),
                Kind::SignalBased(_) => panic!("expected Dca"),
            }
        }
    }

    #[test]
    fn dca_round_trips_through_typed_form() {
        let spec = match parse_any(DCA_EXAMPLE).unwrap() {
            AnySpec::V2(s) => s,
            AnySpec::V1(_) => panic!("expected V2"),
        };
        let reserialized = serde_json::to_string(&spec).unwrap();
        validate_json_v2(&serde_json::from_str(&reserialized).unwrap())
            .expect("reserialized dca spec still passes the v0.2 schema");
        let reparsed = match parse_any(&reserialized).unwrap() {
            AnySpec::V2(s) => s,
            AnySpec::V1(_) => panic!("expected V2"),
        };
        assert_eq!(spec, reparsed);
    }

    #[test]
    fn dca_typed_layer_rejects_numeric_money() {
        // Test that the typed layer rejects numeric (float) JSON for money fields,
        // enforcing the cardinal principle: "money is never a float".
        // Even if the schema gate allowed it, the typed layer must reject it.

        // Test buy_amount as numeric: should fail deserialization
        let bad_numeric_buy =
            DCA_EXAMPLE.replacen("\"buy_amount\": \"100.00\"", "\"buy_amount\": 100.00", 1);
        let value: serde_json::Value = serde_json::from_str(&bad_numeric_buy).unwrap();
        let result = serde_json::from_value::<StrategySpecV2>(value);
        assert!(
            result.is_err(),
            "DcaSpec must reject numeric buy_amount, got Ok"
        );

        // Test that string buy_amount still works
        let good_string_buy = DCA_EXAMPLE;
        let value: serde_json::Value = serde_json::from_str(good_string_buy).unwrap();
        let result = serde_json::from_value::<StrategySpecV2>(value);
        assert!(result.is_ok(), "DcaSpec must accept string buy_amount");

        // Test max_invested as numeric: should fail deserialization
        let bad_numeric_max = DCA_EXAMPLE.replacen(
            "\"max_invested\": \"5200.00\"",
            "\"max_invested\": 5200.00",
            1,
        );
        let value: serde_json::Value = serde_json::from_str(&bad_numeric_max).unwrap();
        let result = serde_json::from_value::<StrategySpecV2>(value);
        assert!(
            result.is_err(),
            "DcaSpec must reject numeric max_invested, got Ok"
        );

        // Test that string max_invested still works
        let value: serde_json::Value = serde_json::from_str(good_string_buy).unwrap();
        let result = serde_json::from_value::<StrategySpecV2>(value);
        assert!(result.is_ok(), "DcaSpec must accept string max_invested");
    }

    #[test]
    fn dca_typed_layer_denies_unknown_field() {
        // Test that the typed layer rejects unknown fields in DcaSpec directly,
        // via the #[serde(deny_unknown_fields)] on DcaSpec struct.
        let bad = DCA_EXAMPLE.replacen(
            "\"buy_amount\": \"100.00\",",
            "\"buy_amount\": \"100.00\", \"unknown_field\": 1,",
            1,
        );
        let value: serde_json::Value = serde_json::from_str(&bad).unwrap();
        let result = serde_json::from_value::<StrategySpecV2>(value);
        assert!(
            result.is_err(),
            "DcaSpec must reject unknown fields at the typed layer"
        );
    }

    const V1_EXAMPLE: &str =
        include_str!("../../../contracts/schemas/examples/btc-reversion-v1.json");

    /// A spec written before `sessions` existed keeps its exact meaning:
    /// regular hours. This is the compatibility guarantee that let the field
    /// be added to a strict, `additionalProperties: false` schema at all.
    #[test]
    fn a_spec_without_sessions_is_regular() {
        let spec = parse_and_validate(V1_EXAMPLE).expect("v0.1 example parses");
        assert_eq!(spec.schedule.sessions, Sessions::Regular);
    }

    /// Crypto has no session, so it answers `None` rather than `Regular` —
    /// callers map that to `Session::Any`. The btc example is crypto, which is
    /// exactly the case that must not be restricted to 09:30-16:00.
    #[test]
    fn a_crypto_spec_has_no_equity_sessions() {
        let spec = parse_any(V1_EXAMPLE).expect("parses");
        assert_eq!(spec.equity_sessions(), None);
    }

    #[test]
    fn an_equity_spec_reports_what_it_asked_for() {
        let regular = V1_EXAMPLE.replace(
            "\"asset_class\": \"crypto\"",
            "\"asset_class\": \"us_equity\"",
        );
        let spec = parse_any(&regular).expect("parses");
        assert_eq!(
            spec.equity_sessions(),
            Some(Sessions::Regular),
            "absent sessions means regular, and an equity spec says so"
        );

        let extended = regular.replace(
            "\"timeframe\":",
            "\"sessions\": \"extended\", \"timeframe\":",
        );
        let spec = parse_any(&extended).expect("parses with sessions");
        assert_eq!(spec.equity_sessions(), Some(Sessions::Extended));
    }

    /// The schema is strict (`additionalProperties: false`), so a typo must be
    /// a rejection and not a silently-ignored field that leaves the spec
    /// trading regular hours while its author believed otherwise.
    #[test]
    fn an_unknown_sessions_value_is_rejected() {
        let bad = V1_EXAMPLE.replace(
            "\"timeframe\":",
            "\"sessions\": \"overnight\", \"timeframe\":",
        );
        assert!(parse_and_validate(&bad).is_err());
    }
}
