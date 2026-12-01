//! The trade-idea pipeline's own status (UI gaps #69, #74–#77): what the
//! committee worker (agent-runner, `GET /ideas/worker`) and the scanner
//! (idea-scout, `GET /ideas/scout`) are doing, and the cross-idea run log
//! core-api serves (`GET /ideas/runs`). Hand-written like `feeds`, so this is
//! the only definition: changes are additive-only (CLAUDE.md principle #3).
//! Serde only and WASM-safe; unknown fields decode, every optional field
//! defaults.
//!
//! Configuration and process facts only. Never a URL, host, key or token, and
//! never a vendor's or a model's free text: a failure is a coarse class.
//! `flag` fields name an env key, never its value. Every "this process" count
//! is relative to `started_at_ns`, so a restart is visible rather than read as
//! a quiet history.

use serde::{Deserialize, Serialize};

/// The required `kind` of each report. core-api checks it before passing a
/// report through, so a URL pointing at the wrong service is a 503, not a
/// convincing wrong report (everything else is optional and would decode).
pub mod kind {
    pub const IDEA_WORKER: &str = "idea_worker";
    pub const IDEA_SCOUT: &str = "idea_scout";
}

/// [`IdeaWorkerReport::state`].
pub mod worker_state {
    /// `IDEA_WORKER_ENABLED` is off.
    pub const DISABLED: &str = "disabled";
    /// Spawned; its router is not built yet.
    pub const STARTING: &str = "starting";
    /// Its last claim found nothing to analyse, or a run just finished.
    pub const IDLE: &str = "idle";
    /// Its last claim was refused for the day's spend cap.
    pub const PAUSED_BUDGET: &str = "paused_budget";
    /// A committee run is in progress ([`IdeaWorkerReport::current`]).
    pub const ANALYZING: &str = "analyzing";
    /// A step failed (core-api unreachable or erroring); it retries next poll.
    pub const RETRYING: &str = "retrying";
    /// The task has ended ([`IdeaWorkerReport::exit`], `stop_reason`).
    pub const STOPPED: &str = "stopped";
}

/// [`IdeaWorkerReport::last_claim`].
pub mod claim {
    pub const WORK: &str = "work";
    pub const NOTHING: &str = "nothing";
    pub const BUDGET_EXHAUSTED: &str = "budget_exhausted";
    pub const ERROR: &str = "error";
}

/// [`IdeaWorkerReport::stop_reason`].
pub mod stop_reason {
    /// The LLM provider could not be built from its configuration.
    pub const PROVIDER_MISCONFIGURED: &str = "provider_misconfigured";
    /// The core-api client could not be built.
    pub const CLIENT_INVALID: &str = "client_invalid";
}

/// [`ScoutReport::state`].
pub mod scout_state {
    pub const DISABLED: &str = "disabled";
    pub const RUNNING: &str = "running";
    pub const STOPPED: &str = "stopped";
}

/// [`ScanSchedule::window`]: which session a scan at `at_et` covers.
pub mod scan_window {
    /// Scheduled before the close: the latest COMPLETED session (premarket).
    pub const PREVIOUS_SESSION: &str = "previous_session";
    /// Scheduled at or after the close: that day's session.
    pub const SAME_SESSION: &str = "same_session";
}

/// [`ScanDay::note`].
pub mod scan_note {
    /// core-api reported this session already scanned (e.g. before a restart).
    pub const ALREADY_RAN_TODAY: &str = "already_ran_today";
    /// The due-time check was deferred: core-api could not be asked.
    pub const CORE_API_UNREACHABLE: &str = "core_api_unreachable";
    pub const WEEKEND: &str = "weekend";
    /// Every attempt failed; the next weekday tries again.
    pub const GAVE_UP: &str = "gave_up";
    /// An admin paused the daily scan (`admin_settings::IDEA_DAILY_SCAN`):
    /// no scan today, and the next runs at the next slot once it is lifted.
    pub const PAUSED: &str = "paused";
}

/// [`ScanAttempt::outcome`].
pub mod scan_outcome {
    pub const POSTED: &str = "posted";
    /// No completed session to scan (a holiday, or data not out yet).
    pub const NO_SESSION: &str = "no_session";
    pub const SESSION_ALREADY_POSTED: &str = "session_already_posted";
    pub const FAILED: &str = "failed";
}

/// [`ScanFailure::source`].
pub mod scan_source {
    pub const MASSIVE: &str = "massive";
    pub const ALPACA: &str = "alpaca";
    pub const FINNHUB: &str = "finnhub";
    pub const FRED: &str = "fred";
    pub const CORE_API: &str = "core_api";
}

/// [`ScanFailure::kind`]. The vendor kinds mirror `context_sources::FailureKind`.
pub mod scan_failure {
    pub const REFUSED: &str = "refused";
    pub const RATE_LIMITED: &str = "rate_limited";
    pub const NOT_FOUND: &str = "not_found";
    pub const UPSTREAM: &str = "upstream";
    pub const MALFORMED: &str = "malformed";
    /// core-api could not be reached.
    pub const TRANSPORT: &str = "transport";
    /// core-api answered with an error status.
    pub const STATUS: &str = "status";
}

/// Keys of a scan's `dropped` map: why a candidate did not become an idea.
/// The scout's (`universe.rs`, `filters.rs`, `scan.rs`) and core-api's
/// (`ideas::http`, at insert). Pinned by tests in both services.
pub mod drop_reason {
    pub const NOT_EQUITY_SYMBOL: &str = "not_equity_symbol";
    pub const HELD: &str = "held";
    pub const NO_PREVIOUS_CLOSE: &str = "no_previous_close";
    pub const BELOW_SHORTLIST: &str = "below_shortlist";
    pub const BARS_UNAVAILABLE: &str = "bars_unavailable";
    pub const PRICE_BELOW_FLOOR: &str = "price_below_floor";
    pub const AVG_VOLUME_BELOW_FLOOR: &str = "avg_volume_below_floor";
    pub const SPREAD_TOO_WIDE: &str = "spread_too_wide";
    pub const INSUFFICIENT_HISTORY: &str = "insufficient_history";
    pub const EARNINGS_BLACKOUT: &str = "earnings_blackout";
    pub const NO_RECENT_NEWS: &str = "no_recent_news";
    // core-api, at insert.
    pub const MALFORMED_SYMBOL: &str = "malformed_symbol";
    pub const MALFORMED_DIRECTION: &str = "malformed_direction";
    pub const HELD_UNKNOWN: &str = "held_unknown";
    pub const COOLDOWN: &str = "cooldown";
    pub const ALREADY_OPEN: &str = "already_open";

    // The scout's swing funnel (`swing_v1`, F-44 D), behind
    // `IDEA_SCAN_FUNNEL=swing`. The movers funnel never emits these.
    //
    // Stage 1, on whole-market bars, the asset list and the universe facts.
    // The first failing rule is the reason.
    /// |one-day change| above `IDEA_SWING_MAX_ABS_CHANGE_PCT`.
    pub const MOVE_TOO_EXTENDED: &str = "move_too_extended";
    /// Session close × volume below `IDEA_SWING_MIN_DOLLAR_VOLUME`.
    pub const DOLLAR_VOLUME_BELOW_FLOOR: &str = "dollar_volume_below_floor";
    /// Absent from the broker's active asset list, or listed not tradable.
    /// Only when the list answered.
    pub const NOT_TRADABLE_AT_BROKER: &str = "not_tradable_at_broker";
    /// The universe facts put it in a tier of `IDEA_SWING_EXCLUDED_CAP_TIERS`.
    pub const CAP_TIER_EXCLUDED: &str = "cap_tier_excluded";
    /// The universe facts' security type is not in `IDEA_SWING_ASSET_CLASSES`.
    pub const ASSET_CLASS_EXCLUDED: &str = "asset_class_excluded";
    /// A blank-check company (SIC in `IDEA_SWING_EXCLUDE_SIC`).
    pub const BLANK_CHECK: &str = "blank_check";
    // Stage 2, on each shortlisted symbol's daily bars and the corporate
    // actions, after `insufficient_history` and `avg_volume_below_floor`.
    /// ATR(14) as a percent of price above `IDEA_SWING_MAX_ATR_PCT`.
    pub const TOO_VOLATILE: &str = "too_volatile";
    /// The one-day move is more than `IDEA_SWING_MAX_MOVE_ATR` ATRs.
    pub const MOVE_TOO_EXTENDED_ATR: &str = "move_too_extended_atr";
    /// The 20-session return above `IDEA_SWING_MAX_RUN_20D_PCT`.
    pub const RUN_TOO_EXTENDED: &str = "run_too_extended";
    /// Volume ratio to the 20-session mean above `IDEA_SWING_MAX_VOLUME_RATIO_20`.
    pub const VOLUME_FRENZY: &str = "volume_frenzy";
    /// A large gap, then sessions pinned in a narrow range: the shape of an
    /// announced cash takeover, which the corporate-actions feed lists only
    /// once processed.
    pub const PINNED_AFTER_GAP: &str = "pinned_after_gap";
    /// A split, spin-off, stock dividend, merger, redemption or worthless
    /// removal dated within the lookback, up to the session.
    pub const CORPORATE_ACTION: &str = "corporate_action";
    /// One of those dated after the session, within the lookahead.
    pub const PENDING_CORPORATE_ACTION: &str = "pending_corporate_action";
    // Stage 2, the setups: each must meet the manager's and the gate's own
    // limits, and a symbol left with none drops.
    /// The setup's level is further from the close than
    /// `IDEA_SWING_LEVEL_MAX_DIST_PCT`.
    pub const LEVEL_TOO_FAR: &str = "level_too_far";
    /// Reward to risk from the setup's own geometry below
    /// `IDEA_SWING_MIN_GEOMETRY_RR` (the gate's floor).
    pub const GEOMETRY_RR_BELOW_FLOOR: &str = "geometry_rr_below_floor";
    /// The invalidation sits under 0.5 ATR from the close (the gate's
    /// noise stop).
    pub const STOP_TOO_TIGHT: &str = "stop_too_tight";
    /// Only a short setup fired, and the asset list does not say shortable.
    pub const SHORT_NOT_SHORTABLE: &str = "short_not_shortable";
    /// Left with no setup, and not for want of shortability.
    pub const NO_SETUP: &str = "no_setup";
    // The walk to top N.
    /// `IDEA_SWING_MAX_PER_SETUP` candidates of its setup already taken.
    pub const SETUP_QUOTA_FULL: &str = "setup_quota_full";
}

/// The scout's funnels by version (F-44 D): what `rank_facts.funnel` and the
/// scout board name. A change to a funnel's algorithm is a new version,
/// judged by a dry run before a values flip.
pub mod funnel {
    /// Today's funnel: the session's biggest movers, ranked by v1's composite.
    pub const MOVERS_V1: &str = "movers_v1";
    /// Named swing setups on liquid shares (`IDEA_SCAN_FUNNEL=swing`).
    pub const SWING_V1: &str = "swing_v1";
}

/// Keys of a scan's `dropped` map that are NOT drops: a source the scan
/// failed open on (it carried on without it). Each counts once per scan.
/// Every one is in `ALL`, which is how a reader (the status page) tells a
/// marker from a drop.
pub mod degraded {
    pub const MOVERS_UNAVAILABLE: &str = "movers_unavailable";
    pub const EARNINGS_CALENDAR_UNAVAILABLE: &str = "earnings_calendar_unavailable";
    pub const SNAPSHOTS_UNAVAILABLE: &str = "snapshots_unavailable";
    // The swing funnel's (F-44 D).
    /// The broker's asset list: no tradability check, and no short admitted.
    pub const ASSET_LIST_UNAVAILABLE: &str = "asset_list_unavailable";
    /// The universe facts (`facts:universe`): the cap-tier, security-type
    /// and blank-check rules are skipped and the facts recorded as null.
    pub const UNIVERSE_FACTS_UNAVAILABLE: &str = "universe_facts_unavailable";
    /// The corporate actions: the bar rules still run.
    pub const CORPORATE_ACTIONS_UNAVAILABLE: &str = "corporate_actions_unavailable";
    /// The benchmark's bars: relative strength scores a neutral 0.5.
    pub const BENCHMARK_UNAVAILABLE: &str = "benchmark_unavailable";
    pub const ALL: &[&str] = &[
        MOVERS_UNAVAILABLE,
        EARNINGS_CALENDAR_UNAVAILABLE,
        SNAPSHOTS_UNAVAILABLE,
        ASSET_LIST_UNAVAILABLE,
        UNIVERSE_FACTS_UNAVAILABLE,
        CORPORATE_ACTIONS_UNAVAILABLE,
        BENCHMARK_UNAVAILABLE,
    ];
}

/// Stored committee-run outcomes (`idea_runs.outcome`, core-api).
pub mod run_outcome {
    pub const ANALYZED: &str = "analyzed";
    pub const REJECTED: &str = "rejected";
    pub const FAILED: &str = "failed";
    /// Refused before a call for the run's own cost cap.
    pub const BUDGET: &str = "budget";
    /// The worker's lease ran out with no report; core-api's sweep closed it.
    pub const LAPSED: &str = "lapsed";
}

/// Coarse classes of a failed committee run, from [`classify_run_error`].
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
    pub const LEASE_LAPSED: &str = "lease_lapsed";
    /// A worker step could not reach core-api, or core-api answered with an
    /// error. Worker report only: never a stored run's class.
    pub const CORE_API: &str = "core_api";
    pub const OTHER: &str = "other";
}

/// The class of a finished run's failure, from its stored outcome and error
/// text (the worker's `CommitteeError` display). `None` for a run that did
/// not fail (analyzed, rejected) or has not finished.
///
/// Here rather than in core-api because core-api must not link `llm`
/// (`scripts/check_vendor_isolation.py`); agent-runner pins every error
/// variant's text to its class with a test, so drift fails CI.
pub fn classify_run_error(outcome: Option<&str>, error: Option<&str>) -> Option<&'static str> {
    match outcome {
        Some(run_outcome::LAPSED) => return Some(run_error::LEASE_LAPSED),
        Some(run_outcome::BUDGET) => return Some(run_error::RUN_CAP),
        Some(run_outcome::FAILED) => {}
        _ => return None,
    }
    let e = error.unwrap_or("");
    let class = if e.starts_with("missing prompt file") {
        run_error::MISSING_PROMPT
    } else if let Some(llm) = e.strip_prefix("llm: ") {
        if llm.starts_with("throttled") {
            run_error::THROTTLED
        } else if llm.starts_with("provider returned ") {
            run_error::PROVIDER_STATUS
        } else if llm.starts_with("http: ") {
            run_error::TRANSPORT
        } else if llm.starts_with("parse: ") {
            run_error::PARSE
        } else if llm.starts_with("empty response")
            || llm.contains("returned only reasoning_content")
        {
            run_error::EMPTY_RESPONSE
        } else if llm.starts_with("model refused") {
            run_error::REFUSED
        } else if llm.starts_with("max_tokens (") {
            run_error::TOKENS_EXHAUSTED
        } else if llm.starts_with("misconfigured: ") {
            run_error::MISCONFIGURED
        } else if llm.starts_with("budget exceeded") {
            run_error::RUN_CAP
        } else {
            run_error::OTHER
        }
    } else {
        run_error::OTHER
    };
    Some(class)
}

/// `GET /ideas/worker` (agent-runner).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IdeaWorkerReport {
    /// [`kind::IDEA_WORKER`].
    pub kind: String,
    pub generated_at_ns: i64,
    pub started_at_ns: i64,
    pub enabled: bool,
    /// [`worker_state`].
    pub state: String,
    /// The env key that disabled it, when disabled.
    #[serde(default)]
    pub flag: Option<String>,
    /// `mock`, `anthropic`, `deepseek`, `kimi`: the provider the worker built.
    #[serde(default)]
    pub provider: Option<String>,
    /// Whether that provider spends money (false for mock).
    #[serde(default)]
    pub live: Option<bool>,
    #[serde(default)]
    pub models_by_tier: Option<ModelsByTier>,
    /// The per-run spend cap, a decimal string (USD).
    #[serde(default)]
    pub run_cap_usd: Option<String>,
    #[serde(default)]
    pub poll_secs: Option<u64>,
    /// How long without a claim before a polling state reads as stalled.
    #[serde(default)]
    pub stale_after_secs: Option<u64>,
    /// Computed when the report is generated, on the worker's own clock.
    #[serde(default)]
    pub stalled: bool,
    /// [`claim`].
    #[serde(default)]
    pub last_claim: Option<String>,
    #[serde(default)]
    pub last_claim_at_ns: Option<i64>,
    #[serde(default)]
    pub current: Option<CurrentRun>,
    #[serde(default)]
    pub last_finished_at_ns: Option<i64>,
    /// [`run_error`] class of the last failed run.
    #[serde(default)]
    pub last_error_class: Option<String>,
    #[serde(default)]
    pub last_error_at_ns: Option<i64>,
    /// When a step last failed to reach core-api (a claim or a write).
    /// Kept apart from `last_error_*`, which say how the last run went: one
    /// unreachable poll during a deploy is not a verdict on the provider.
    #[serde(default)]
    pub last_step_error_at_ns: Option<i64>,
    /// `feeds::exit`, once stopped.
    #[serde(default)]
    pub exit: Option<String>,
    /// [`stop_reason`].
    #[serde(default)]
    pub stop_reason: Option<String>,
    /// Runs this process reported (result or failure), and how many failed.
    #[serde(default)]
    pub runs_reported: u64,
    #[serde(default)]
    pub runs_failed: u64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ModelsByTier {
    #[serde(default)]
    pub frontier: Option<String>,
    #[serde(default)]
    pub cheap: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CurrentRun {
    pub run_id: i64,
    pub idea_id: String,
    pub symbol: String,
    pub started_at_ns: i64,
}

/// `GET /ideas/scout` (idea-scout).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScoutReport {
    /// [`kind::IDEA_SCOUT`].
    pub kind: String,
    pub generated_at_ns: i64,
    pub started_at_ns: i64,
    pub enabled: bool,
    /// [`scout_state`].
    pub state: String,
    #[serde(default)]
    pub flag: Option<String>,
    /// `feeds::exit`, once stopped.
    #[serde(default)]
    pub exit: Option<String>,
    #[serde(default)]
    pub schedule: Option<ScanSchedule>,
    #[serde(default)]
    pub today: Option<ScanDay>,
    /// The latest attempt since this process started; `None` is "none yet",
    /// never "no failures".
    #[serde(default)]
    pub last_attempt: Option<ScanAttempt>,
    #[serde(default)]
    pub last_tick_at_ns: Option<i64>,
    #[serde(default)]
    pub last_tick_error_at_ns: Option<i64>,
    #[serde(default)]
    pub poll_secs: Option<u64>,
    #[serde(default)]
    pub stale_after_secs: Option<u64>,
    #[serde(default)]
    pub stalled: bool,
    /// Whether the daily scan is paused (`admin_settings::IDEA_DAILY_SCAN`)
    /// as the scout last read it from core-api; `None` before its first read,
    /// or from a scout that predates the setting.
    #[serde(default)]
    pub scan_paused: Option<bool>,
    /// When the scout last read that setting successfully.
    #[serde(default)]
    pub scan_switch_read_at_ns: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScanSchedule {
    /// `HH:MM`, New York time.
    pub at_et: String,
    /// [`scan_window`], derived by the scout from its own close rule.
    pub window: String,
    #[serde(default)]
    pub weekdays_only: bool,
    #[serde(default)]
    pub top_n: Option<u32>,
    #[serde(default)]
    pub max_attempts: Option<u32>,
    /// The funnel version the scout runs, one of [`funnel`] (F-44 D), fixed
    /// at boot like the rest of the schedule: the same name the scan's
    /// candidates carry as `rank_facts.funnel`. `None` from an older scout.
    #[serde(default)]
    pub funnel: Option<String>,
    /// The next weekday slot not yet done. Holidays are found only when the
    /// scan runs (it posts `no_session`).
    #[serde(default)]
    pub next_at_ns: Option<i64>,
    /// Today's slot has passed, it is not done, and attempts remain.
    #[serde(default)]
    pub due: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScanDay {
    /// `YYYY-MM-DD`, New York date.
    pub date_et: String,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default)]
    pub done: bool,
    /// [`scan_note`].
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub deferred_at_ns: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScanAttempt {
    pub at_ns: i64,
    /// [`scan_outcome`].
    pub outcome: String,
    /// The as-of date the scan resolved (`YYYY-MM-DD`).
    #[serde(default)]
    pub as_of: Option<String>,
    #[serde(default)]
    pub session_date: Option<String>,
    #[serde(default)]
    pub universe: Option<i64>,
    #[serde(default)]
    pub ranked: Option<i64>,
    #[serde(default)]
    pub posted: Option<i64>,
    #[serde(default)]
    pub inserted: Option<i64>,
    #[serde(default)]
    pub macro_stored: Option<bool>,
    #[serde(default)]
    pub failure: Option<ScanFailure>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScanFailure {
    /// [`scan_source`].
    pub source: String,
    /// [`scan_failure`].
    pub kind: String,
    #[serde(default)]
    pub status: Option<u16>,
}

/// `GET /ideas/runs` (core-api): committee runs across every idea, newest
/// first, over an ET-day window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IdeaRunsPage {
    /// The window actually used (RFC3339), after clamping.
    pub since: String,
    pub limit: u32,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default)]
    pub runs: Vec<IdeaRunRow>,
    /// Over the whole window, not just this page.
    pub totals: IdeaRunTotals,
    /// Per New York day, newest first.
    #[serde(default)]
    pub by_day: Vec<IdeaRunDay>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IdeaRunRow {
    pub run_id: i64,
    pub idea_id: String,
    pub symbol: String,
    /// The idea's origin (scan or operator).
    #[serde(default)]
    pub origin: Option<String>,
    /// RFC3339.
    pub started_at: String,
    #[serde(default)]
    pub finished_at: Option<String>,
    /// [`run_outcome`]; `None` while the run is open.
    #[serde(default)]
    pub outcome: Option<String>,
    /// [`run_error`], from [`classify_run_error`]. Never the raw error text.
    #[serde(default)]
    pub error_class: Option<String>,
    /// Decimal string (USD).
    pub cost_usd: String,
    #[serde(default)]
    pub tokens_in: Option<i64>,
    #[serde(default)]
    pub tokens_out: Option<i64>,
    #[serde(default)]
    pub models: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct IdeaRunTotals {
    pub runs: i64,
    /// Decimal string (USD).
    pub cost_usd: String,
    #[serde(default)]
    pub tokens_in: i64,
    #[serde(default)]
    pub tokens_out: i64,
    /// Count per [`run_outcome`]; open runs are counted in `open`.
    #[serde(default)]
    pub by_outcome: std::collections::BTreeMap<String, i64>,
    #[serde(default)]
    pub open: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IdeaRunDay {
    /// `YYYY-MM-DD`, New York date of `started_at` (the daily cap's day).
    pub day_et: String,
    pub runs: i64,
    /// Decimal string (USD).
    pub cost_usd: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_minimal_worker_report_decodes_and_unknown_fields_are_ignored() {
        let r: IdeaWorkerReport = serde_json::from_str(
            r#"{"kind":"idea_worker","generated_at_ns":2,"started_at_ns":1,
                "enabled":false,"state":"disabled","flag":"IDEA_WORKER_ENABLED",
                "a_later_field":{"x":1}}"#,
        )
        .unwrap();
        assert_eq!(r.kind, kind::IDEA_WORKER);
        assert_eq!(r.state, worker_state::DISABLED);
        assert!(!r.stalled && r.current.is_none() && r.runs_reported == 0);
    }

    #[test]
    fn a_report_without_kind_is_refused() {
        let no_kind = r#"{"generated_at_ns":2,"started_at_ns":1,"enabled":true,"state":"running"}"#;
        assert!(serde_json::from_str::<ScoutReport>(no_kind).is_err());
        assert!(serde_json::from_str::<IdeaWorkerReport>(no_kind).is_err());
    }

    #[test]
    fn a_full_scout_report_round_trips() {
        let r = ScoutReport {
            kind: kind::IDEA_SCOUT.into(),
            generated_at_ns: 10,
            started_at_ns: 1,
            enabled: true,
            state: scout_state::RUNNING.into(),
            flag: None,
            exit: None,
            schedule: Some(ScanSchedule {
                at_et: "08:30".into(),
                window: scan_window::PREVIOUS_SESSION.into(),
                weekdays_only: true,
                top_n: Some(5),
                max_attempts: Some(3),
                funnel: Some(funnel::SWING_V1.into()),
                next_at_ns: Some(99),
                due: false,
            }),
            today: Some(ScanDay {
                date_et: "2026-10-09".into(),
                attempts: 1,
                done: false,
                note: None,
                deferred_at_ns: None,
            }),
            last_attempt: Some(ScanAttempt {
                at_ns: 5,
                outcome: scan_outcome::FAILED.into(),
                as_of: None,
                session_date: None,
                universe: None,
                ranked: None,
                posted: None,
                inserted: None,
                macro_stored: None,
                failure: Some(ScanFailure {
                    source: scan_source::MASSIVE.into(),
                    kind: scan_failure::RATE_LIMITED.into(),
                    status: Some(429),
                }),
            }),
            last_tick_at_ns: Some(9),
            last_tick_error_at_ns: None,
            poll_secs: Some(30),
            stale_after_secs: Some(120),
            stalled: false,
            scan_paused: Some(true),
            scan_switch_read_at_ns: Some(8),
        };
        let json = serde_json::to_string(&r).unwrap();
        assert_eq!(serde_json::from_str::<ScoutReport>(&json).unwrap(), r);
    }

    /// The pause fields are additive (DECISIONS 26): a report from a scout
    /// that predates them reads as `None`, never as "on".
    #[test]
    fn a_scout_report_without_the_pause_fields_reads_none() {
        let older = r#"{"kind":"idea_scout","generated_at_ns":2,"started_at_ns":1,
            "enabled":true,"state":"running"}"#;
        let r: ScoutReport = serde_json::from_str(older).unwrap();
        assert_eq!((r.scan_paused, r.scan_switch_read_at_ns), (None, None));
    }

    /// `ScanSchedule.funnel` is additive (F-44 D): a schedule from a scout
    /// built before it reads as `None`, and a reader built before it (the
    /// pre-funnel shape, mirrored below) still decodes a schedule that has it.
    #[test]
    fn a_schedule_without_a_funnel_reads_none_and_an_older_reader_ignores_one() {
        let older_scout = r#"{"at_et":"08:30","window":"previous_session",
            "weekdays_only":true,"top_n":5,"max_attempts":3,"next_at_ns":99,"due":false}"#;
        let s: ScanSchedule = serde_json::from_str(older_scout).unwrap();
        assert_eq!(s.funnel, None);
        assert_eq!(
            (s.top_n, s.max_attempts, s.next_at_ns),
            (Some(5), Some(3), Some(99))
        );

        let newer = ScanSchedule {
            funnel: Some(funnel::MOVERS_V1.into()),
            ..s
        };
        let json = serde_json::to_string(&newer).unwrap();
        assert!(json.contains(r#""funnel":"movers_v1""#), "{json}");
        assert_eq!(serde_json::from_str::<ScanSchedule>(&json).unwrap(), newer);

        /// `ScanSchedule` as it was before `funnel`.
        #[derive(Debug, PartialEq, Deserialize)]
        struct PreFunnel {
            at_et: String,
            window: String,
            #[serde(default)]
            top_n: Option<u32>,
            #[serde(default)]
            due: bool,
        }
        let old_reader: PreFunnel = serde_json::from_str(&json).unwrap();
        assert_eq!(
            old_reader,
            PreFunnel {
                at_et: "08:30".into(),
                window: scan_window::PREVIOUS_SESSION.into(),
                top_n: Some(5),
                due: false,
            }
        );
    }

    /// `(NAME, value)` of every `pub const NAME: &str` in `pub mod <module>`,
    /// read from this file's own source. Rust cannot list a module's
    /// constants, and a hand-kept list would miss the constant someone adds
    /// without updating it, which is the case these tests are for.
    fn str_consts_of(module: &str) -> Vec<(String, String)> {
        let src = include_str!("idea_ops.rs");
        let head = format!("\npub mod {module} {{\n");
        let start = src.find(&head).expect("module in source") + head.len();
        let body = &src[start..];
        let body = &body[..body.find("\n}\n").expect("module end")];
        body.lines()
            .filter_map(|l| l.trim().strip_prefix("pub const "))
            .filter(|l| !l.starts_with("ALL:"))
            .map(|l| {
                // One line each, so a constant cannot slip past the parse.
                let (name, rest) = l.split_once(": &str = \"").expect(l);
                let value = rest.strip_suffix("\";").expect(l);
                (name.to_string(), value.to_string())
            })
            .collect()
    }

    #[test]
    fn scan_drop_reasons_and_markers_are_distinct_and_every_marker_is_in_all() {
        let drops = str_consts_of("drop_reason");
        let markers = str_consts_of("degraded");
        // The parse found the real constants, first and last of each.
        for (pair, list) in [
            (
                ("NOT_EQUITY_SYMBOL", drop_reason::NOT_EQUITY_SYMBOL),
                &drops,
            ),
            (("SETUP_QUOTA_FULL", drop_reason::SETUP_QUOTA_FULL), &drops),
            (
                ("MOVERS_UNAVAILABLE", degraded::MOVERS_UNAVAILABLE),
                &markers,
            ),
            (
                ("BENCHMARK_UNAVAILABLE", degraded::BENCHMARK_UNAVAILABLE),
                &markers,
            ),
        ] {
            let pair = (pair.0.to_string(), pair.1.to_string());
            assert!(list.contains(&pair), "{pair:?} not parsed");
        }

        // One key space (a scan's `dropped` map): every string distinct, and
        // each constant named for its value.
        let mut seen = std::collections::BTreeSet::new();
        for (name, value) in drops.iter().chain(&markers) {
            assert!(seen.insert(value.as_str()), "{value} is used twice");
            assert_eq!(*name, value.to_ascii_uppercase(), "{name} = {value:?}");
        }

        // `degraded::ALL` is exactly the markers: one left out would read as
        // a drop on the status page.
        let mut all: Vec<&str> = degraded::ALL.to_vec();
        let mut consts: Vec<&str> = markers.iter().map(|(_, v)| v.as_str()).collect();
        all.sort_unstable();
        consts.sort_unstable();
        assert_eq!(all, consts);
    }

    #[test]
    fn a_runs_page_decodes_with_defaults() {
        let p: IdeaRunsPage = serde_json::from_str(
            r#"{"since":"2026-10-03T04:00:00Z","limit":50,
                "runs":[{"run_id":1,"idea_id":"idea_x","symbol":"AAPL",
                         "started_at":"2026-10-09T12:31:00Z","cost_usd":"0.42"}],
                "totals":{"runs":1,"cost_usd":"0.42"}}"#,
        )
        .unwrap();
        assert!(!p.has_more && p.by_day.is_empty());
        assert_eq!(p.runs[0].outcome, None);
        assert_eq!(p.totals.open, 0);
    }

    #[test]
    fn run_errors_classify_from_outcome_and_committee_text() {
        let failed = Some(run_outcome::FAILED);
        let cases = [
            ("llm: throttled", run_error::THROTTLED),
            (
                "llm: provider returned 529: overloaded",
                run_error::PROVIDER_STATUS,
            ),
            ("llm: http: error sending request", run_error::TRANSPORT),
            ("llm: parse: expected value", run_error::PARSE),
            (
                "llm: empty response after processing",
                run_error::EMPTY_RESPONSE,
            ),
            (
                "llm: deepseek returned only reasoning_content (12 chars); content was empty",
                run_error::EMPTY_RESPONSE,
            ),
            ("llm: model refused (cyber)", run_error::REFUSED),
            (
                "llm: max_tokens (2048) spent before any text",
                run_error::TOKENS_EXHAUSTED,
            ),
            ("llm: misconfigured: no key", run_error::MISCONFIGURED),
            (
                "llm: budget exceeded: spent 1, this call could cost up to 2, cap 2",
                run_error::RUN_CAP,
            ),
            (
                "missing prompt file idea_bull.md",
                run_error::MISSING_PROMPT,
            ),
            ("something new", run_error::OTHER),
        ];
        for (text, want) in cases {
            assert_eq!(classify_run_error(failed, Some(text)), Some(want), "{text}");
        }
        assert_eq!(classify_run_error(failed, None), Some(run_error::OTHER));
        assert_eq!(
            classify_run_error(Some(run_outcome::LAPSED), None),
            Some(run_error::LEASE_LAPSED)
        );
        assert_eq!(
            classify_run_error(Some(run_outcome::BUDGET), Some("llm: budget exceeded")),
            Some(run_error::RUN_CAP)
        );
        assert_eq!(classify_run_error(Some(run_outcome::ANALYZED), None), None);
        assert_eq!(classify_run_error(Some(run_outcome::REJECTED), None), None);
        assert_eq!(
            classify_run_error(None, None),
            None,
            "an open run did not fail"
        );
    }
}
