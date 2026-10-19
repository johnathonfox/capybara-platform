//! "Ask the analyst" for a bracket's levels (DECISIONS 24): storage and
//! routes for the operator's request that an LLM analyst propose a stop and
//! a target for the ticket.
//!
//! Who does what:
//! - **The operator** (a human session) asks from the ticket: an instrument,
//!   a side, an entry. core-api computes the rule-based suggestion from its
//!   own split-adjusted daily bars and queues the ask with those facts
//!   (`POST /market/levels/{instrument_id}/analyst`, beside
//!   `GET /market/levels`), within open and per-day limits.
//! - **agent-runner's levels worker** (service token) claims it, makes one
//!   model call behind its own per-ask spend cap, and reports the proposal
//!   and what it cost.
//! - **core-api** checks the proposal ([`trade_idea::levels::check_analyst`]):
//!   sides, tick grid, the idea gate's reward/risk and noise floors, all
//!   recomputed from the prices; the model's stated ratio is flagged, never
//!   used. The ticket offers to use only a proposal that passes, and only the
//!   operator's own click fills the fields and their own submit sends the
//!   order. Nothing here touches the order path.
//!
//! Off unless `LEVELS_ANALYST_ENABLED=true`, which only the paper host's
//! overlay sets (`scripts/check_overlay_policy.py`).
pub mod db;
pub mod http;

use rust_decimal::Decimal;

pub use http::{router, AnalystState};

/// Every knob, read from env with defaults.
#[derive(Debug, Clone, PartialEq)]
pub struct AnalystConfig {
    /// `LEVELS_ANALYST_ENABLED`: whether asks are taken at all.
    pub enabled: bool,
    /// LLM spend on asks per New York day. A claim is refused when the day's
    /// spend, plus every claimed ask's cap, plus this ask's cap would pass it.
    pub daily_cost_cap_usd: Decimal,
    /// Asks per New York day.
    pub daily_max: i64,
    /// Asks queued or claimed at once.
    pub max_open: i64,
    /// A queued ask nobody claims in this long expires.
    pub queue_secs: i64,
    /// A claim's lease: a claimed ask not reported by then fails, counted at
    /// its cap.
    pub lease_secs: i64,
    /// Completed daily bars handed to the analyst.
    pub bars_shown: usize,
}

impl AnalystConfig {
    pub fn from_env() -> Self {
        Self {
            enabled: common::config::env_parse("LEVELS_ANALYST_ENABLED", false),
            daily_cost_cap_usd: dec_env("LEVELS_ANALYST_DAILY_COST_CAP_USD", Decimal::TWO),
            daily_max: common::config::env_parse("LEVELS_ANALYST_DAILY_MAX", 20),
            max_open: common::config::env_parse("LEVELS_ANALYST_MAX_OPEN", 2),
            queue_secs: common::config::env_parse("LEVELS_ANALYST_QUEUE_SECS", 120),
            lease_secs: common::config::env_parse("LEVELS_ANALYST_LEASE_SECS", 120),
            bars_shown: common::config::env_parse::<usize>("LEVELS_ANALYST_BARS_SHOWN", 30)
                .clamp(5, 120),
        }
    }
}

/// A malformed money value falls back to the default and says so by NAME
/// only, like `briefs::config`.
fn dec_env(key: &str, default: Decimal) -> Decimal {
    match std::env::var(key) {
        Err(_) => default,
        Ok(raw) => raw.trim().parse().unwrap_or_else(|_| {
            tracing::warn!(
                env_var = key,
                "failed to parse {key} as Decimal; using default"
            );
            default
        }),
    }
}
