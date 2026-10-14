//! Every trade-idea knob, read from env with the defaults PLAN.md names.
use rust_decimal::Decimal;
use trade_idea::IdeaGateConfig;

#[derive(Debug, Clone, PartialEq)]
pub struct IdeasConfig {
    /// Total LLM spend per ET day; `/ideas/claim` refuses past it.
    pub daily_cost_cap_usd: Decimal,
    /// "Analyze symbol" requests per ET day.
    pub adhoc_daily_max: i64,
    /// A symbol dismissed, rejected or submitted within this window is not
    /// re-queued by a scan (operator requests skip it).
    pub cooldown_hours: i64,
    /// How long an idea may wait for context and analysis before it expires.
    pub pending_max_age_hours: i64,
    /// Lease on a claimed idea; a worker that dies loses it after this.
    pub context_lease_secs: i64,
    pub analyze_lease_secs: i64,
    /// Attempts before an idea is marked failed.
    pub max_attempts: i16,
    /// Largest stored context payload.
    pub max_context_bytes: usize,
    pub list_default_limit: i64,
    pub list_max_limit: i64,
    /// `GET /ideas/runs` (UI gap #76): rows per page, and how many New York
    /// days the window covers by default and at most.
    pub runs_default_limit: i64,
    pub runs_max_limit: i64,
    pub runs_default_days: i64,
    pub runs_max_days: i64,
    pub sweep_interval_secs: u64,
    pub gate: IdeaGateConfig,
}

impl IdeasConfig {
    pub fn from_env() -> Self {
        let g = IdeaGateConfig::default();
        Self {
            daily_cost_cap_usd: dec_env("IDEA_DAILY_COST_CAP_USD", Decimal::from(20)),
            adhoc_daily_max: common::config::env_parse("IDEA_ADHOC_DAILY_MAX", 20),
            cooldown_hours: common::config::env_parse("IDEA_COOLDOWN_HOURS", 4),
            pending_max_age_hours: common::config::env_parse("IDEA_PENDING_MAX_AGE_HOURS", 24),
            context_lease_secs: common::config::env_parse("IDEA_CONTEXT_LEASE_SECS", 300),
            analyze_lease_secs: common::config::env_parse("IDEA_ANALYZE_LEASE_SECS", 900),
            max_attempts: common::config::env_parse("IDEA_MAX_ATTEMPTS", 3),
            max_context_bytes: common::config::env_parse("IDEA_MAX_CONTEXT_BYTES", 512 * 1024),
            list_default_limit: common::config::env_parse("IDEA_LIST_DEFAULT_LIMIT", 100),
            list_max_limit: common::config::env_parse("IDEA_LIST_MAX_LIMIT", 500),
            runs_default_limit: common::config::env_parse("IDEA_RUNS_DEFAULT_LIMIT", 50),
            runs_max_limit: common::config::env_parse("IDEA_RUNS_MAX_LIMIT", 500),
            runs_default_days: common::config::env_parse("IDEA_RUNS_DEFAULT_DAYS", 7),
            runs_max_days: common::config::env_parse("IDEA_RUNS_MAX_DAYS", 90),
            sweep_interval_secs: common::config::env_parse("IDEA_SWEEP_INTERVAL_SECS", 60),
            gate: IdeaGateConfig {
                min_risk_reward: dec_env("IDEA_MIN_RISK_REWARD", g.min_risk_reward),
                stated_tolerance: dec_env("IDEA_STATED_TOLERANCE", g.stated_tolerance),
                entry_band_pct: dec_env("IDEA_ENTRY_BAND_PCT", g.entry_band_pct),
                noise_stop_atr_fraction: dec_env(
                    "IDEA_NOISE_STOP_ATR_FRACTION",
                    g.noise_stop_atr_fraction,
                ),
            },
        }
    }
}

/// A malformed money value falls back to the default and says so by NAME
/// only, like `llm::router`'s price parsing.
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
