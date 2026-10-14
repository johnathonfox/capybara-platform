//! Every strategy-brief knob (DECISIONS 22), read from env with defaults.
use rust_decimal::Decimal;

/// `strategy_briefs.objective`'s CHECK in migration 0025.
pub const OBJECTIVE_BACKSTOP_CHARS: usize = 4000;

#[derive(Debug, Clone, PartialEq)]
pub struct BriefsConfig {
    /// LLM spend on brief runs per New York day. A claim is refused when the
    /// day's spend, plus every in-flight run's cap, plus this run's cap
    /// would pass it: a hard ceiling, not a soft one.
    pub daily_cost_cap_usd: Decimal,
    /// Briefs an operator may create per New York day (cancelled ones count).
    pub daily_max: i64,
    /// Briefs queued or authoring at once.
    pub max_open: i64,
    pub objective_min_chars: usize,
    pub objective_max_chars: usize,
    /// A claim's lease; the worker's heartbeat extends it.
    pub lease_secs: i64,
    /// Authoring attempts before a brief fails.
    pub max_attempts: i16,
    /// A queued brief nobody claims expires after this.
    pub queued_max_age_hours: i64,
    pub sweep_interval_secs: u64,
    pub list_default_limit: i64,
    pub list_max_limit: i64,
    /// Largest stored transcript; a bigger one is dropped, not truncated.
    pub transcript_max_bytes: usize,
}

impl BriefsConfig {
    pub fn from_env() -> Self {
        Self::clamped(Self {
            daily_cost_cap_usd: dec_env("BRIEF_DAILY_COST_CAP_USD", Decimal::from(5)),
            daily_max: common::config::env_parse("BRIEF_DAILY_MAX", 10),
            max_open: common::config::env_parse("BRIEF_MAX_OPEN", 3),
            objective_min_chars: common::config::env_parse("BRIEF_OBJECTIVE_MIN_CHARS", 10),
            objective_max_chars: common::config::env_parse("BRIEF_OBJECTIVE_MAX_CHARS", 1000),
            lease_secs: common::config::env_parse("BRIEF_LEASE_SECS", 600),
            max_attempts: common::config::env_parse("BRIEF_MAX_ATTEMPTS", 2),
            queued_max_age_hours: common::config::env_parse("BRIEF_QUEUED_MAX_AGE_HOURS", 24),
            sweep_interval_secs: common::config::env_parse("BRIEF_SWEEP_INTERVAL_SECS", 60),
            list_default_limit: common::config::env_parse("BRIEF_LIST_DEFAULT_LIMIT", 50),
            list_max_limit: common::config::env_parse("BRIEF_LIST_MAX_LIMIT", 200),
            transcript_max_bytes: common::config::env_parse("BRIEF_TRANSCRIPT_MAX_BYTES", 131_072),
        })
    }

    /// Objective limits inside what the table can hold (migration 0025's
    /// backstop is 1..=4000 chars): past it, a valid create would be a 500.
    fn clamped(mut c: Self) -> Self {
        let (min, max) = (c.objective_min_chars, c.objective_max_chars);
        c.objective_max_chars = max.clamp(1, OBJECTIVE_BACKSTOP_CHARS);
        c.objective_min_chars = min.clamp(1, c.objective_max_chars);
        if (min, max) != (c.objective_min_chars, c.objective_max_chars) {
            tracing::warn!(
                min = c.objective_min_chars,
                max = c.objective_max_chars,
                "BRIEF_OBJECTIVE_*_CHARS clamped to the table's 1..={OBJECTIVE_BACKSTOP_CHARS}"
            );
        }
        c
    }

    pub fn limits(&self) -> contracts::brief_ops::BriefLimits {
        contracts::brief_ops::BriefLimits {
            objective_min_chars: self.objective_min_chars,
            objective_max_chars: self.objective_max_chars,
        }
    }
}

/// A malformed money value falls back to the default and says so by NAME
/// only, like `ideas::config`.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn objective_limits_stay_inside_the_table() {
        let base = BriefsConfig::from_env();
        let c = BriefsConfig::clamped(BriefsConfig {
            objective_min_chars: 0,
            objective_max_chars: 9000,
            ..base.clone()
        });
        assert_eq!((c.objective_min_chars, c.objective_max_chars), (1, 4000));
        let c = BriefsConfig::clamped(BriefsConfig {
            objective_min_chars: 50,
            objective_max_chars: 20,
            ..base
        });
        assert_eq!((c.objective_min_chars, c.objective_max_chars), (20, 20));
    }
}
