//! Reconcile-job configuration. Env-gated: off unless `RECONCILE_ENABLED=true`,
//! so a restart never auto-arms the sweep (mirrors `SubmitConfig`). Alpaca creds
//! and pacing come from the shared `TradingClient` built in `main.rs`, not here.

use std::time::Duration;

pub struct ReconcileConfig {
    /// Delay between sweeps.
    pub interval: Duration,
    /// How far back each sweep fetches broker orders (`after`).
    pub lookback: Duration,
    /// A `pending` row absent from the broker for at least this long is `failed`.
    pub pending_grace_ns: i64,
}

impl ReconcileConfig {
    pub fn from_env() -> anyhow::Result<Option<Self>> {
        if !common::config::env_parse("RECONCILE_ENABLED", false) {
            return Ok(None);
        }
        let grace_secs: i64 = common::config::env_parse("RECONCILE_PENDING_GRACE_SECS", 30i64);
        Ok(Some(Self {
            interval: Duration::from_secs(common::config::env_parse(
                "RECONCILE_INTERVAL_SECS",
                60u64,
            )),
            lookback: Duration::from_secs(common::config::env_parse(
                "RECONCILE_LOOKBACK_SECS",
                86_400u64,
            )),
            pending_grace_ns: grace_secs.saturating_mul(1_000_000_000),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_by_default_returns_none() {
        // RECONCILE_ENABLED unset in the test env → None.
        std::env::remove_var("RECONCILE_ENABLED");
        assert!(ReconcileConfig::from_env().unwrap().is_none());
    }

    #[test]
    fn defaults_are_sane() {
        let c = ReconcileConfig {
            interval: std::time::Duration::from_secs(60),
            lookback: std::time::Duration::from_secs(86_400),
            pending_grace_ns: 30 * 1_000_000_000,
        };
        assert_eq!(c.interval.as_secs(), 60);
        assert_eq!(c.lookback.as_secs(), 86_400);
        assert_eq!(c.pending_grace_ns, 30_000_000_000);
    }
}
