//! Environment resolution.
//!
//! `resolve` is pure and `from_env` is the only function that reads the real
//! environment — the seam `FactoryScheduleConfig` established, so tests never
//! mutate `std::env` and race every other test in the binary.

use std::time::Duration;

/// Alpaca's documented snapshot batch ceiling as measured: 2,000 symbols
/// answered in ~2.5s / 1.2MB. A technical page bound, not a business knob.
const MAX_BATCH: usize = 2_000;

#[derive(Debug, Clone, PartialEq)]
pub struct ScannerConfig {
    pub interval: Duration,
    pub top_n: usize,
    pub batch_size: usize,
    pub ttl: Duration,
    pub feed: String,
    pub data_base: String,
    pub trading_base: String,
    pub min_interval: Duration,
    pub redis_url: String,
}

/// Broker credentials, kept apart from [`ScannerConfig`] so the config can be
/// logged and this cannot.
#[derive(Clone)]
pub struct Credentials {
    pub key_id: String,
    pub secret: String,
}

impl ScannerConfig {
    /// `None` unless `SCANNER_ENABLED=true`. Supplying credentials arms
    /// nothing on its own — the same separation every other gate in this
    /// platform uses, and the reason `k3d-is-armed` had to be learned once.
    #[allow(clippy::too_many_arguments)]
    pub fn resolve(
        enabled: bool,
        interval_secs: Option<u64>,
        top_n: Option<usize>,
        batch_size: Option<usize>,
        ttl_secs: Option<u64>,
        feed: Option<String>,
        data_base: Option<String>,
        trading_base: Option<String>,
        min_interval_ms: Option<u64>,
        redis_url: Option<String>,
    ) -> Option<Self> {
        if !enabled {
            return None;
        }
        let interval = Duration::from_secs(interval_secs.filter(|s| *s > 0).unwrap_or(60));
        Some(Self {
            interval,
            top_n: top_n.filter(|n| *n > 0).unwrap_or(300),
            // Clamped rather than trusted: a larger batch is refused by the
            // vendor and a zero one would scan nothing while looking healthy.
            batch_size: batch_size
                .filter(|n| *n > 0)
                .unwrap_or(MAX_BATCH)
                .min(MAX_BATCH),
            ttl: Self::ttl(interval, ttl_secs),
            feed: feed.unwrap_or_else(|| "iex".to_string()),
            data_base: data_base.unwrap_or_else(|| "https://data.alpaca.markets".to_string()),
            trading_base: trading_base
                .unwrap_or_else(|| "https://paper-api.alpaca.markets".to_string()),
            min_interval: Duration::from_millis(min_interval_ms.unwrap_or(300)),
            redis_url: redis_url.unwrap_or_else(|| "redis://localhost:6379".to_string()),
        })
    }

    /// The published scan's lifetime.
    ///
    /// Floored at three intervals, because a TTL shorter than the refresh
    /// cadence expires the document *between* passes: the screen would flip to
    /// "no scan" and back every minute, which reads as an outage rather than a
    /// setting. The floor makes that particular misconfiguration unreachable.
    fn ttl(interval: Duration, ttl_secs: Option<u64>) -> Duration {
        let asked = Duration::from_secs(ttl_secs.unwrap_or(300));
        asked.max(interval * 3)
    }

    /// Whether this scan sees the consolidated tape.
    ///
    /// On the free IEX feed a pre-market scan ranks ~0.65% of actual volume
    /// (measured 2026-08-18: 3 AAPL pre-market bars against SIP's 320). The
    /// scan still runs — refusing to start would be worse than saying so — but
    /// the answer is published with the scan so nobody reads a board built on
    /// a fraction of the tape as though it were the market.
    pub fn full_tape(&self) -> bool {
        self.feed == "sip"
    }

    pub fn from_env() -> Option<Self> {
        Self::resolve(
            common::config::env_parse("SCANNER_ENABLED", false),
            env_num("SCANNER_INTERVAL_SECS"),
            env_num("SCANNER_TOP_N"),
            env_num("SCANNER_BATCH_SIZE"),
            env_num("SCANNER_TTL_SECS"),
            // Scanner-specific first, falling back to the platform-wide
            // setting. Two knobs because they have different blast radii: the
            // scanner is useless on IEX (0.65% of pre-market volume), but
            // moving `ALPACA_DATA_FEED` also re-points the live equity
            // WebSocket in feed-handlers, and a display feature must not
            // change what the market-data spine ingests.
            std::env::var("SCANNER_DATA_FEED")
                .ok()
                .or_else(|| std::env::var("ALPACA_DATA_FEED").ok()),
            std::env::var("ALPACA_DATA_REST_URL").ok(),
            std::env::var("ALPACA_TRADING_REST_URL").ok(),
            env_num("REST_MIN_INTERVAL_MS"),
            std::env::var("REDIS_URL").ok(),
        )
    }
}

impl Credentials {
    /// `None` when either half is absent — a half-configured client would fail
    /// on every request instead of at startup.
    pub fn from_env() -> Option<Self> {
        let key_id = std::env::var("ALPACA_KEY_ID")
            .ok()
            .filter(|v| !v.is_empty())?;
        let secret = std::env::var("ALPACA_SECRET_KEY")
            .ok()
            .filter(|v| !v.is_empty())?;
        Some(Self { key_id, secret })
    }
}

fn env_num<T: std::str::FromStr>(key: &str) -> Option<T> {
    std::env::var(key).ok().and_then(|v| v.parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn armed() -> Option<ScannerConfig> {
        ScannerConfig::resolve(true, None, None, None, None, None, None, None, None, None)
    }

    #[test]
    fn disarmed_by_default_even_with_everything_else_set() {
        let cfg = ScannerConfig::resolve(
            false,
            Some(60),
            Some(300),
            Some(2000),
            Some(300),
            Some("sip".to_string()),
            None,
            None,
            None,
            None,
        );

        assert_eq!(cfg, None, "credentials and settings must not arm the scan");
    }

    #[test]
    fn defaults_are_the_documented_ones() {
        let cfg = armed().unwrap();

        assert_eq!(cfg.interval, Duration::from_secs(60));
        assert_eq!(cfg.top_n, 300);
        assert_eq!(cfg.batch_size, MAX_BATCH);
        assert_eq!(cfg.data_base, "https://data.alpaca.markets");
    }

    /// Paper by omission, exactly like the order path: no live URL default.
    #[test]
    fn trading_base_defaults_to_paper() {
        assert_eq!(
            armed().unwrap().trading_base,
            "https://paper-api.alpaca.markets"
        );
    }

    #[test]
    fn batch_size_is_clamped_to_the_vendor_ceiling() {
        let cfg = ScannerConfig::resolve(
            true,
            None,
            None,
            Some(50_000),
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();

        assert_eq!(cfg.batch_size, MAX_BATCH);
    }

    #[test]
    fn a_zero_batch_size_falls_back_rather_than_scanning_nothing() {
        let cfg = ScannerConfig::resolve(
            true,
            None,
            None,
            Some(0),
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();

        assert_eq!(cfg.batch_size, MAX_BATCH);
    }

    /// A TTL under the refresh cadence would expire the document between
    /// passes and make a healthy scanner look like an outage.
    #[test]
    fn ttl_is_floored_at_three_intervals() {
        let cfg = ScannerConfig::resolve(
            true,
            Some(60),
            None,
            None,
            Some(10),
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();

        assert_eq!(cfg.ttl, Duration::from_secs(180));
    }

    #[test]
    fn a_generous_ttl_is_kept_as_asked() {
        let cfg = ScannerConfig::resolve(
            true,
            Some(60),
            None,
            None,
            Some(900),
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();

        assert_eq!(cfg.ttl, Duration::from_secs(900));
    }

    #[test]
    fn the_default_feed_is_not_the_full_tape_and_says_so() {
        assert!(!armed().unwrap().full_tape());

        let sip = ScannerConfig::resolve(
            true,
            None,
            None,
            None,
            None,
            Some("sip".to_string()),
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert!(sip.full_tape());
    }

    #[test]
    fn a_zero_interval_falls_back_rather_than_spinning() {
        let cfg = ScannerConfig::resolve(
            true,
            Some(0),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();

        assert_eq!(cfg.interval, Duration::from_secs(60));
    }
}
