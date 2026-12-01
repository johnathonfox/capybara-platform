//! Strategy briefs (DECISIONS 22): the operator writes a brief, agent-runner's
//! brief worker authors a spec for it on demand, core-api's own promotion gate
//! approves or rejects it, and activation stays a separate admin step.
//!
//! Hand-written like `idea_ops`, so this is the only definition shared by
//! core-api, agent-runner and web-ui: changes are additive-only (CLAUDE.md
//! principle #3). Serde only and WASM-safe; unknown fields decode, optional
//! fields default.
//!
//! The verdict on a brief's spec is never carried here as the worker's claim:
//! core-api reads it from its own promotion records ([`RegistryVerdictView`]).

use serde::{Deserialize, Serialize};

use crate::registry::{AssetClass, Registry};

/// Longest lineage id strategy-controller can deploy: a Deployment named
/// `bot-runtime-<id>` must fit a 63-character DNS label. The spec schema
/// allows 64; a brief refuses anything over this so an approved version can
/// always be run.
pub const MAX_DEPLOYABLE_STRATEGY_ID_LEN: usize = 51;
/// Lineage ids a brief may not name: path segments `/strategies/{id}`
/// already routes elsewhere (F-19).
pub const RESERVED_STRATEGY_IDS: &[&str] = &["drift"];

/// `kind` of the brief worker's own report (`GET /briefs/worker`).
pub mod kind {
    pub const BRIEF_WORKER: &str = "brief_worker";
}

/// A brief's stored status.
pub mod brief_status {
    pub const QUEUED: &str = "queued";
    pub const AUTHORING: &str = "authoring";
    pub const DONE: &str = "done";
    pub const FAILED: &str = "failed";
    pub const CANCELLED: &str = "cancelled";
    pub const EXPIRED: &str = "expired";
    pub const OPEN: &[&str] = &[QUEUED, AUTHORING];
}

/// A brief run's outcome. `approved` / `rejected` are core-api's own reading
/// of its promotion record for the version the run registered.
pub mod run_outcome {
    pub const APPROVED: &str = "approved";
    pub const REJECTED: &str = "rejected";
    /// A version was registered but no promotion was recorded for it.
    pub const UNPROMOTED: &str = "unpromoted";
    pub const FAILED: &str = "failed";
    /// Stopped by its own per-run spend cap.
    pub const BUDGET: &str = "budget";
    /// Its lease lapsed with no report.
    pub const LAPSED: &str = "lapsed";
}

/// Coarse classes of a failed brief run (the worker sends one; core-api
/// stores `other` for anything it does not know).
pub mod run_error {
    pub const RUN_CAP: &str = "run_cap";
    pub const THROTTLED: &str = "throttled";
    pub const PROVIDER_STATUS: &str = "provider_status";
    pub const TRANSPORT: &str = "transport";
    pub const PARSE: &str = "parse";
    pub const EMPTY_RESPONSE: &str = "empty_response";
    pub const REFUSED: &str = "refused";
    pub const TOKENS_EXHAUSTED: &str = "tokens_exhausted";
    pub const MISCONFIGURED: &str = "misconfigured";
    pub const MISSING_PROMPT: &str = "missing_prompt";
    /// The model's spec failed strict validation after its retries.
    pub const INVALID_SPEC: &str = "invalid_spec";
    /// Too few stored bars for the gate's backtest window.
    pub const INSUFFICIENT_HISTORY: &str = "insufficient_history";
    pub const BARS_UNAVAILABLE: &str = "bars_unavailable";
    /// The local backtest could not run.
    pub const BACKTEST: &str = "backtest";
    /// core-api's registry refused the spec or its promotion (4xx).
    pub const REGISTRY_REFUSED: &str = "registry_refused";
    pub const REGISTRY_UNREACHABLE: &str = "registry_unreachable";
    pub const LEASE_LAPSED: &str = "lease_lapsed";
    pub const CORE_API: &str = "core_api";
    pub const OTHER: &str = "other";
    pub const ALL: &[&str] = &[
        RUN_CAP,
        THROTTLED,
        PROVIDER_STATUS,
        TRANSPORT,
        PARSE,
        EMPTY_RESPONSE,
        REFUSED,
        TOKENS_EXHAUSTED,
        MISCONFIGURED,
        MISSING_PROMPT,
        INVALID_SPEC,
        INSUFFICIENT_HISTORY,
        BARS_UNAVAILABLE,
        BACKTEST,
        REGISTRY_REFUSED,
        REGISTRY_UNREACHABLE,
        LEASE_LAPSED,
        CORE_API,
        OTHER,
    ];
}

/// Why a new brief was refused (`error` of a 4xx from `POST /briefs`).
pub mod refusal {
    pub const UNKNOWN_INSTRUMENT: &str = "unknown_instrument";
    /// A `SYM.US` id outside the registry. No longer sent: since DECISIONS 23
    /// such a brief follows its equity. Kept so an older reader still decodes
    /// it (additive-only).
    pub const SYNTHETIC_INSTRUMENT: &str = "synthetic_instrument";
    pub const OBJECTIVE_TOO_SHORT: &str = "objective_too_short";
    pub const OBJECTIVE_TOO_LONG: &str = "objective_too_long";
    pub const OBJECTIVE_CONTROL_CHARS: &str = "objective_control_chars";
    pub const STRATEGY_ID_SHAPE: &str = "strategy_id_shape";
    pub const STRATEGY_ID_TOO_LONG: &str = "strategy_id_too_long";
    pub const STRATEGY_ID_RESERVED: &str = "strategy_id_reserved";
    pub const DAILY_LIMIT: &str = "daily_limit";
    pub const TOO_MANY_OPEN: &str = "too_many_open";
    /// The lineage already belongs to a different brief, or (for a derived
    /// id) to versions no brief registered (BACKLOG `SB-1`).
    pub const LINEAGE_COLLISION: &str = "lineage_collision";
    pub const LINEAGE_INSTRUMENT_MISMATCH: &str = "lineage_instrument_mismatch";
    /// The registry reserves the instrument from the factory (DECISIONS 33).
    pub const FACTORY_EXCLUDED: &str = "factory_excluded";
}

/// Why a brief is long-only.
pub mod long_only_reason {
    /// The operator asked for it (the default).
    pub const OPERATOR: &str = "operator";
    /// Crypto cannot be sold short at the broker.
    pub const CRYPTO: &str = "crypto";
    /// The operator asked for shorts and the broker will not short the
    /// equity; core-api made the brief long-only at create (BACKLOG `SB-2`).
    pub const NOT_SHORTABLE: &str = "not_shortable";
}

/// [`BriefView::waiting_for`]: why a queued brief is not claimed yet.
pub mod waiting_for {
    /// Its equity is followed and its history is still loading (DECISIONS
    /// 23): the gate could not backtest it yet, so no run is spent on it.
    pub const HISTORY: &str = "history";
}

/// [`BriefWorkerReport::state`].
pub mod worker_state {
    pub const DISABLED: &str = "disabled";
    pub const STARTING: &str = "starting";
    pub const IDLE: &str = "idle";
    pub const PAUSED_BUDGET: &str = "paused_budget";
    /// The agents are writing the spec.
    pub const AUTHORING: &str = "authoring";
    /// The spec is registered; core-api's gate is backtesting it.
    pub const VERIFYING: &str = "verifying";
    pub const RETRYING: &str = "retrying";
    pub const STOPPED: &str = "stopped";
}

/// [`BriefWorkerReport::stop_reason`].
pub mod stop_reason {
    pub const PROVIDER_MISCONFIGURED: &str = "provider_misconfigured";
    pub const CLIENT_INVALID: &str = "client_invalid";
    /// `AGENT_SUBMIT_ENABLED` is off: a run would spend and register nothing.
    pub const REGISTRY_SUBMIT_DISARMED: &str = "registry_submit_disarmed";
    pub const PROMPTS_MISSING: &str = "prompts_missing";
    pub const MARKETDATA_UNREACHABLE: &str = "marketdata_unreachable";
}

/// `POST /briefs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewBrief {
    pub instrument_id: String,
    pub objective: String,
    /// Defaults to true; crypto is long-only whatever is sent.
    #[serde(default)]
    pub long_only: Option<bool>,
    /// An explicit lineage name; otherwise core-api derives one.
    #[serde(default)]
    pub strategy_id: Option<String>,
}

/// The limits a new brief is checked against.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BriefLimits {
    pub objective_min_chars: usize,
    pub objective_max_chars: usize,
}

/// A brief that passed [`check_new_brief`]: the normalised objective and the
/// effective long-only choice. The lineage is decided by core-api.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckedBrief {
    pub instrument_id: String,
    /// `false` for a `SYM.US` equity outside the registry: core-api follows it
    /// before queueing the brief (DECISIONS 23).
    pub in_registry: bool,
    pub objective: String,
    pub long_only: bool,
    pub long_only_reason: &'static str,
    /// The operator's lineage name, already checked by [`strategy_id_shape`].
    pub strategy_id: Option<String>,
}

/// A refusal code ([`refusal`]) with a sentence an operator can act on.
#[derive(Debug, Clone, PartialEq)]
pub struct Refusal {
    pub code: &'static str,
    pub message: String,
}

fn refuse(code: &'static str, message: impl Into<String>) -> Refusal {
    Refusal {
        code,
        message: message.into(),
    }
}

/// `brief_<32 lowercase hex>`.
pub fn is_brief_id(s: &str) -> bool {
    s.len() == 38
        && s.starts_with("brief_")
        && s[6..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// An operator's lineage name: a slug `^[a-z0-9][a-z0-9-]*[a-z0-9]$`, 3 to
/// [`MAX_DEPLOYABLE_STRATEGY_ID_LEN`] characters, not reserved. Refused, never
/// reshaped: a reshaped name is a lineage the operator did not ask for.
pub fn strategy_id_shape(id: &str) -> Result<(), Refusal> {
    let b = id.as_bytes();
    let ok_char = |c: &u8| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-';
    let edge = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    if id.len() > MAX_DEPLOYABLE_STRATEGY_ID_LEN {
        return Err(refuse(
            refusal::STRATEGY_ID_TOO_LONG,
            format!(
                "A lineage name can be at most {MAX_DEPLOYABLE_STRATEGY_ID_LEN} characters, so its bot can be deployed."
            ),
        ));
    }
    // No `--`: the pipeline names lineages by slugging, which folds a run of
    // dashes into one, so `a--b` would be registered as `a-b`, outside the
    // brief.
    if b.len() < 3
        || !b.iter().all(ok_char)
        || !edge(b[0])
        || !edge(b[b.len() - 1])
        || id.contains("--")
    {
        return Err(refuse(
            refusal::STRATEGY_ID_SHAPE,
            "A lineage name is 3 or more lowercase letters, digits and single dashes, starting and ending with a letter or digit.",
        ));
    }
    if RESERVED_STRATEGY_IDS.contains(&id) {
        return Err(refuse(
            refusal::STRATEGY_ID_RESERVED,
            format!("`{id}` is reserved."),
        ));
    }
    Ok(())
}

/// Check a new brief against the registry and the limits. Pure: core-api
/// runs it on every create, web-ui runs it before sending.
///
/// - The instrument is a registry instrument, or a US stock outside the
///   registry, which the brief follows (DECISIONS 23). A stock comes as a
///   bare symbol in any case (`nvda`) or a `SYM.US` id; a registry equity
///   named by its symbol (`aapl`) is the registry's own id. Crypto outside
///   the registry is refused: only stocks are followed. Whether the broker
///   lists the stock as tradable, and the followed set's cap, are core-api's
///   to check ([`crate::followed::check_follow`] is the pure half).
/// - The objective is trimmed with line endings normalised to `\n`; other
///   control characters are refused. It goes into the agents' prompt as the
///   operator's own words, so it is bounded, never trusted to be short.
/// - Crypto is long-only whatever is asked; otherwise the operator's choice,
///   defaulting to long-only.
/// - An instrument the registry marks `factory: false` is refused, however
///   it is named (DECISIONS 33).
pub fn check_new_brief(
    registry: &Registry,
    brief: &NewBrief,
    limits: &BriefLimits,
) -> Result<CheckedBrief, Refusal> {
    let (instrument_id, asset_class, in_registry) =
        resolve_instrument(registry, &brief.instrument_id)?;
    if !factory_allows(registry, &instrument_id) {
        return Err(refuse(
            refusal::FACTORY_EXCLUDED,
            format!(
                "{instrument_id} is reserved from the strategy factory; it is traded by its own desk, or not at all."
            ),
        ));
    }
    let objective = brief.objective.replace("\r\n", "\n").replace('\r', "\n");
    let objective = objective.trim().to_string();
    if objective
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(refuse(
            refusal::OBJECTIVE_CONTROL_CHARS,
            "The objective contains control characters.",
        ));
    }
    let n = objective.chars().count();
    if n < limits.objective_min_chars {
        return Err(refuse(
            refusal::OBJECTIVE_TOO_SHORT,
            format!(
                "Describe the objective in at least {} characters.",
                limits.objective_min_chars
            ),
        ));
    }
    if n > limits.objective_max_chars {
        return Err(refuse(
            refusal::OBJECTIVE_TOO_LONG,
            format!(
                "The objective is {n} characters; the limit is {}.",
                limits.objective_max_chars
            ),
        ));
    }
    let strategy_id = match brief.strategy_id.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(s) => {
            strategy_id_shape(s)?;
            Some(s.to_string())
        }
    };
    let (long_only, long_only_reason) = match asset_class {
        AssetClass::Crypto => (true, long_only_reason::CRYPTO),
        AssetClass::UsEquity => (brief.long_only.unwrap_or(true), long_only_reason::OPERATOR),
    };
    Ok(CheckedBrief {
        instrument_id,
        in_registry,
        objective,
        long_only,
        long_only_reason,
        strategy_id,
    })
}

/// Whether the strategy factory may author for `instrument_id`: false only
/// for a registry instrument marked `factory: false` (DECISIONS 33). The
/// scheduled factory and the on-request briefs both ask this one function.
pub fn factory_allows(registry: &Registry, instrument_id: &str) -> bool {
    registry.get(instrument_id).is_none_or(|i| i.factory)
}

/// The instrument a brief names: `(id, asset class, in the registry)`.
/// A registry id as written, a registry equity by its symbol, or a stock
/// outside the registry as its `SYM.US` id ([`crate::followed::check_follow`]).
fn resolve_instrument(
    registry: &Registry,
    raw: &str,
) -> Result<(String, AssetClass, bool), Refusal> {
    let t = raw.trim();
    if let Some(i) = registry
        .get(t)
        .or_else(|| registry.get(&t.to_ascii_uppercase()))
    {
        return Ok((i.id.clone(), i.asset_class, true));
    }
    match crate::followed::check_follow(registry, t) {
        Ok(id) => Ok((id, AssetClass::UsEquity, false)),
        // A registry equity by its bare symbol (`aapl`): `check_follow`
        // names the registry id it found.
        Err(r) if r.code == crate::followed::refusal::IN_REGISTRY => {
            let upper = t.to_ascii_uppercase();
            let symbol = crate::registry::equity_symbol_of_id(&upper).unwrap_or(&upper);
            crate::registry::synthetic_equity_id(symbol)
                .and_then(|id| registry.get(&id))
                .map(|i| (i.id.clone(), i.asset_class, true))
                .ok_or_else(|| unknown(t))
        }
        Err(_) => Err(unknown(t)),
    }
}

fn unknown(t: &str) -> Refusal {
    refuse(
        refusal::UNKNOWN_INSTRUMENT,
        format!("{t} is not a registry instrument or a US stock symbol."),
    )
}

/// core-api's own verdict on a registered version: the registry's status for
/// it and its newest promotion record. Never the worker's claim.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegistryVerdictView {
    pub strategy_id: String,
    pub version: i32,
    /// `candidate` / `approved` / `rejected` / `retired`.
    pub status: String,
    /// `Pass` / `Fail` from the newest promotion record; `None` when there is
    /// none yet.
    #[serde(default)]
    pub verdict: Option<String>,
    /// The kinds of violation in that record (`min_trades`, ...).
    #[serde(default)]
    pub violations: Vec<String>,
    /// Whether this version is the lineage's active one right now.
    #[serde(default)]
    pub active: bool,
}

/// One brief run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BriefRunView {
    pub run_id: i64,
    /// RFC3339.
    pub started_at: String,
    #[serde(default)]
    pub finished_at: Option<String>,
    /// [`run_outcome`]; `None` while running.
    #[serde(default)]
    pub outcome: Option<String>,
    pub run_cap_usd: String,
    pub cost_usd: String,
    /// The cost is the run's cap, counted because its lease lapsed.
    #[serde(default)]
    pub cost_estimated: bool,
    #[serde(default)]
    pub tokens_in: Option<i64>,
    #[serde(default)]
    pub tokens_out: Option<i64>,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub strategy_version: Option<i32>,
    #[serde(default)]
    pub error_class: Option<String>,
    /// e.g. `short_side_on_long_only`: the spec contradicts the brief.
    #[serde(default)]
    pub brief_check: Option<String>,
    /// Detail only (`GET /briefs/{id}`): the agents' turns.
    #[serde(default)]
    pub transcript: Option<serde_json::Value>,
    #[serde(default)]
    pub verdict: Option<RegistryVerdictView>,
}

/// A brief as listed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BriefView {
    pub id: String,
    pub instrument_id: String,
    pub objective: String,
    pub long_only: bool,
    pub long_only_reason: String,
    pub strategy_id: String,
    /// `derived` / `operator`.
    pub strategy_id_source: String,
    /// [`brief_status`], with a queued brief past its expiry read as expired.
    pub status: String,
    #[serde(default)]
    pub status_reason: Option<String>,
    pub attempts: i32,
    #[serde(default)]
    pub max_attempts: i32,
    pub created_by: String,
    pub created_at: String,
    #[serde(default)]
    pub finished_at: Option<String>,
    /// Summed over its runs (decimal string, USD).
    pub cost_usd: String,
    #[serde(default)]
    pub runs: i64,
    /// The newest run's registered version and core-api's verdict on it.
    #[serde(default)]
    pub latest: Option<RegistryVerdictView>,
    #[serde(default)]
    pub latest_brief_check: Option<String>,
    /// The newest run's [`run_error`] class, when it failed (added with the
    /// UI, so a failed brief says why without opening its runs).
    #[serde(default)]
    pub latest_error_class: Option<String>,
    /// Some run's cost is its cap, held because its lease lapsed, until (if
    /// ever) it reports what it really spent.
    #[serde(default)]
    pub cost_estimated: bool,
    /// What a queued brief waits on before the worker may claim it
    /// ([`waiting_for`]); `None` when nothing holds it back.
    #[serde(default)]
    pub waiting_for: Option<String>,
}

/// `GET /briefs/{id}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BriefDetail {
    pub brief: BriefView,
    #[serde(default)]
    pub runs: Vec<BriefRunView>,
}

/// `GET /briefs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BriefList {
    #[serde(default)]
    pub briefs: Vec<BriefView>,
}

/// `GET /briefs/budget`: today's (New York day) spend and caps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BriefBudget {
    pub day_start: String,
    pub spent_usd: String,
    /// The caps of runs still in flight, held against the daily cap.
    pub reserved_usd: String,
    pub cap_usd: String,
    pub remaining_usd: String,
    pub briefs_today: i64,
    pub daily_max: i64,
    pub open: i64,
    pub max_open: i64,
    pub objective_min_chars: i64,
    pub objective_max_chars: i64,
}

/// `POST /briefs` on success.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BriefCreated {
    pub id: String,
    pub strategy_id: String,
    /// An open brief for the same lineage already existed; this is it.
    #[serde(default)]
    pub existing: bool,
    /// The side rule the brief got: `long_only_reason` is `not_shortable`
    /// when the operator asked for shorts on an equity the broker will not
    /// short (BACKLOG `SB-2`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_only_reason: Option<String>,
}

/// The run the worker is on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CurrentBriefRun {
    pub run_id: i64,
    pub brief_id: String,
    pub instrument_id: String,
    pub strategy_id: String,
    /// [`worker_state`]: authoring, then verifying once registered.
    pub stage: String,
    #[serde(default)]
    pub version: Option<i32>,
    pub started_at_ns: i64,
}

/// `GET /briefs/worker` (agent-runner, through core-api).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BriefWorkerReport {
    /// [`kind::BRIEF_WORKER`].
    pub kind: String,
    pub generated_at_ns: i64,
    pub started_at_ns: i64,
    pub enabled: bool,
    /// [`worker_state`].
    pub state: String,
    #[serde(default)]
    pub flag: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub live: Option<bool>,
    #[serde(default)]
    pub models_by_tier: Option<crate::idea_ops::ModelsByTier>,
    #[serde(default)]
    pub run_cap_usd: Option<String>,
    #[serde(default)]
    pub poll_secs: Option<u64>,
    #[serde(default)]
    pub stale_after_secs: Option<u64>,
    #[serde(default)]
    pub stalled: bool,
    #[serde(default)]
    pub last_claim: Option<String>,
    #[serde(default)]
    pub last_claim_at_ns: Option<i64>,
    #[serde(default)]
    pub current: Option<CurrentBriefRun>,
    #[serde(default)]
    pub last_finished_at_ns: Option<i64>,
    #[serde(default)]
    pub last_error_class: Option<String>,
    #[serde(default)]
    pub last_error_at_ns: Option<i64>,
    /// When a step last failed to reach core-api (a claim or a write).
    /// Kept apart from `last_error_*`, which say how the last run went: one
    /// unreachable poll during a deploy is not a verdict on the provider.
    #[serde(default)]
    pub last_step_error_at_ns: Option<i64>,
    #[serde(default)]
    pub exit: Option<String>,
    #[serde(default)]
    pub stop_reason: Option<String>,
    #[serde(default)]
    pub runs_reported: u64,
    #[serde(default)]
    pub runs_failed: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> BriefLimits {
        BriefLimits {
            objective_min_chars: 10,
            objective_max_chars: 1000,
        }
    }

    fn brief(instrument: &str, objective: &str) -> NewBrief {
        NewBrief {
            instrument_id: instrument.into(),
            objective: objective.into(),
            long_only: None,
            strategy_id: None,
        }
    }

    fn check(b: &NewBrief) -> Result<CheckedBrief, Refusal> {
        check_new_brief(&Registry::load_default().unwrap(), b, &limits())
    }

    #[test]
    fn a_registry_equity_brief_defaults_to_long_only() {
        let c = check(&brief(
            "MSFT.US",
            "  Fade 3-day overreactions\r\nafter earnings  ",
        ))
        .unwrap();
        assert_eq!(c.instrument_id, "MSFT.US");
        assert_eq!(c.objective, "Fade 3-day overreactions\nafter earnings");
        assert!(c.long_only);
        assert_eq!(c.long_only_reason, long_only_reason::OPERATOR);
        let mut b = brief("SPY.US", "a trend-following idea");
        b.long_only = Some(false);
        assert!(!check(&b).unwrap().long_only);
    }

    /// DECISIONS 33: the registry reserves SOXL and SOXS from the factory,
    /// however the instrument is named.
    #[test]
    fn an_instrument_reserved_from_the_factory_is_refused() {
        for raw in ["SOXL.US", "soxl", " SOXL ", "soxl.us", "SOXS.US", "soxs"] {
            let r = check(&brief(raw, "a trend-following idea")).unwrap_err();
            assert_eq!(r.code, refusal::FACTORY_EXCLUDED, "{raw:?}");
        }
    }

    #[test]
    fn factory_allows_every_other_instrument() {
        let reg = Registry::load_default().unwrap();
        assert!(!factory_allows(&reg, "SOXL.US"));
        assert!(!factory_allows(&reg, "SOXS.US"));
        for id in ["SPY.US", "MSFT.US", "BTC-USD.X", "NVDA.US"] {
            assert!(factory_allows(&reg, id), "{id}");
        }
    }

    #[test]
    fn crypto_is_long_only_whatever_is_asked() {
        let mut b = brief("BTC-USD.X", "mean reversion on the hour");
        b.long_only = Some(false);
        let c = check(&b).unwrap();
        assert!(c.long_only);
        assert_eq!(c.long_only_reason, long_only_reason::CRYPTO);
    }

    /// DECISIONS 23: a stock outside the registry is briefed as its `SYM.US`
    /// id, to be followed; it is never mistaken for a registry instrument.
    #[test]
    fn a_stock_outside_the_registry_is_briefed_as_its_followed_id() {
        for raw in ["NVDA.US", "nvda", " NVDA ", "nvda.us"] {
            let c = check(&brief(raw, "anything long enough")).unwrap();
            assert_eq!(c.instrument_id, "NVDA.US", "{raw:?}");
            assert!(!c.in_registry, "{raw:?}");
            assert!(c.long_only, "an equity defaults to long-only");
            assert_eq!(c.long_only_reason, long_only_reason::OPERATOR);
        }
        let mut b = brief("BRK.B", "anything long enough");
        b.long_only = Some(false);
        let c = check(&b).unwrap();
        assert_eq!(c.instrument_id, "BRK.B.US");
        assert!(!c.long_only, "the operator's side rule stands");
    }

    /// A registry equity by its symbol is the registry instrument, so it is
    /// never followed.
    #[test]
    fn a_registry_equity_by_its_symbol_is_the_registry_instrument() {
        for raw in ["MSFT.US", "msft", "MSFT", "msft.us"] {
            let c = check(&brief(raw, "anything long enough")).unwrap();
            assert_eq!(c.instrument_id, "MSFT.US", "{raw:?}");
            assert!(c.in_registry, "{raw:?}");
        }
        assert!(
            check(&brief("BTC-USD.X", "anything long enough"))
                .unwrap()
                .in_registry
        );
    }

    /// Only stocks are followed: crypto outside the registry, a crypto
    /// pair's symbol, and anything malformed are refused.
    #[test]
    fn crypto_outside_the_registry_and_malformed_ids_are_refused() {
        for raw in [
            "DOGE-USD.X",
            "BTCUSD",
            "BTCUSD.US",
            "",
            "AB CD",
            "TOOLONGSYMBOL",
        ] {
            assert_eq!(
                check(&brief(raw, "anything long enough")).unwrap_err().code,
                refusal::UNKNOWN_INSTRUMENT,
                "{raw:?}"
            );
        }
    }

    #[test]
    fn the_objective_is_bounded_and_plain() {
        assert_eq!(
            check(&brief("MSFT.US", "short")).unwrap_err().code,
            refusal::OBJECTIVE_TOO_SHORT
        );
        let long = "x".repeat(1001);
        assert_eq!(
            check(&brief("MSFT.US", &long)).unwrap_err().code,
            refusal::OBJECTIVE_TOO_LONG
        );
        assert!(check(&brief("MSFT.US", &"x".repeat(1000))).is_ok());
        assert_eq!(
            check(&brief("MSFT.US", "a long enough\u{0007} objective"))
                .unwrap_err()
                .code,
            refusal::OBJECTIVE_CONTROL_CHARS
        );
        assert!(check(&brief("MSFT.US", "tabs\tand\nnewlines are fine")).is_ok());
    }

    #[test]
    fn lineage_names_are_refused_never_reshaped() {
        assert!(strategy_id_shape("msft-earnings-fade").is_ok());
        assert!(strategy_id_shape(&"a".repeat(51)).is_ok());
        assert_eq!(
            strategy_id_shape(&"a".repeat(52)).unwrap_err().code,
            refusal::STRATEGY_ID_TOO_LONG
        );
        for bad in ["MSFT", "-lead", "trail-", "ab", "a b c", "a_b_c", "a--b"] {
            assert_eq!(
                strategy_id_shape(bad).unwrap_err().code,
                refusal::STRATEGY_ID_SHAPE,
                "{bad}"
            );
        }
        assert_eq!(
            strategy_id_shape("drift").unwrap_err().code,
            refusal::STRATEGY_ID_RESERVED
        );
        let mut b = brief("MSFT.US", "anything long enough");
        b.strategy_id = Some("MSFT Fade".into());
        assert_eq!(check(&b).unwrap_err().code, refusal::STRATEGY_ID_SHAPE);
        b.strategy_id = Some("  ".into());
        assert_eq!(check(&b).unwrap().strategy_id, None, "blank means derive");
    }

    #[test]
    fn brief_ids_are_strictly_shaped() {
        assert!(is_brief_id("brief_0123456789abcdef0123456789abcdef"));
        assert!(!is_brief_id("brief_0123456789ABCDEF0123456789abcdef"));
        assert!(!is_brief_id("idea_0123456789abcdef0123456789abcdef"));
        assert!(!is_brief_id("brief_../../x"));
    }

    #[test]
    fn a_worker_report_decodes_with_unknown_fields_and_requires_kind() {
        let r: BriefWorkerReport = serde_json::from_value(serde_json::json!({
            "kind": "brief_worker", "generated_at_ns": 2, "started_at_ns": 1,
            "enabled": true, "state": "verifying", "later": 1,
            "current": {"run_id": 3, "brief_id": "brief_x", "instrument_id": "MSFT.US",
                        "strategy_id": "msft-us-1a2b", "stage": "verifying", "version": 4,
                        "started_at_ns": 1}
        }))
        .unwrap();
        assert_eq!(r.current.unwrap().version, Some(4));
        assert!(
            serde_json::from_value::<BriefWorkerReport>(serde_json::json!({
                "generated_at_ns": 2, "started_at_ns": 1, "enabled": true, "state": "idle"
            }))
            .is_err()
        );
    }
}
