//! Every idea-scout knob, from env. Defaults are PLAN.md's ("Trade ideas"
//! section) and, for the structural filters, v1's
//! (`capybara-dashboard/app/config.py` `structural_filter_*`).

use std::str::FromStr;
use std::time::Duration;

use anyhow::{bail, Context};
use chrono::NaiveTime;
use common::config::{env_or, env_parse};
use context_sources::alpaca::{AlpacaConfig, Feed};
use context_sources::finnhub::FinnhubConfig;
use context_sources::fred::FredConfig;
use context_sources::massive::MassiveConfig;
use context_sources::TextLimits;
use rust_decimal::Decimal;

#[derive(Debug, Clone)]
pub struct ScoutConfig {
    pub core_api_url: String,
    pub service_token: String,
    pub alpaca: AlpacaConfig,
    pub massive: MassiveConfig,
    pub finnhub: FinnhubConfig,
    pub fred: FredConfig,
    pub scan: ScanConfig,
    pub context: ContextConfig,
}

/// The post-close scan.
#[derive(Debug, Clone)]
pub struct ScanConfig {
    /// Run the scan at or after this New York time on a trading day.
    pub run_at_et: NaiveTime,
    /// Candidates handed to core-api per scan (PLAN: top 5).
    pub top_n: usize,
    /// Rows asked of the movers screener, per side.
    pub movers_top: u32,
    /// Symbols that get per-symbol bars and the full screener.
    pub shortlist: usize,
    /// Daily bars fetched per symbol; above the screener's 55-bar floor.
    pub bars_lookback: u32,
    pub min_price: Decimal,
    pub min_avg_volume_20d: Decimal,
    pub max_spread_bps: Decimal,
    /// v1: a candidate within this many trading days of earnings is dropped.
    pub earnings_blackout_days: i64,
    pub earnings_lookahead_days: i64,
    pub news_days_back: i64,
    pub news_min_articles: usize,
    /// v1 `_TOP_MOVER_BONUS`: movers always outrank non-movers.
    pub mover_bonus: Decimal,
}

/// The context loop.
#[derive(Debug, Clone)]
pub struct ContextConfig {
    pub poll: Duration,
    pub claim_limit: u32,
    pub news_limit: u32,
    pub macro_series: Vec<String>,
    pub macro_observations: u32,
}

/// One half of the Alpaca key pair. `IDEA_`-prefixed keys win when the pair is
/// set (both halves), so a host can give idea-scout its own market-data keys
/// without handing `ALPACA_*` to every service there: on the paper host that
/// would arm feed-handlers' stream on the same account and contend for its
/// two market-data connections (BACKLOG F-15). The halves are never mixed:
/// either both come from `IDEA_ALPACA_*` or both from `ALPACA_*`.
fn secret_pair_member(key: &str, other: &str) -> anyhow::Result<String> {
    let scoped = |k: &str| {
        std::env::var(format!("IDEA_{k}"))
            .ok()
            .filter(|v| !v.trim().is_empty())
    };
    match (scoped(key), scoped(other)) {
        (Some(v), Some(_)) => Ok(v),
        (Some(_), None) | (None, Some(_)) => {
            bail!("IDEA_{key} and IDEA_{other} must be set together")
        }
        (None, None) => secret(key),
    }
}

fn secret(key: &str) -> anyhow::Result<String> {
    let v = std::env::var(key).with_context(|| format!("{key} not set"))?;
    if v.trim().is_empty() {
        bail!("{key} is empty");
    }
    Ok(v)
}

fn dec(key: &str, default: &str) -> anyhow::Result<Decimal> {
    let raw = env_or(key, default);
    Decimal::from_str(raw.trim()).with_context(|| format!("{key}={raw:?} is not a decimal"))
}

fn ms(key: &str, default: u64) -> Duration {
    Duration::from_millis(env_parse(key, default))
}

impl ScoutConfig {
    /// `Ok(None)` when the worker is switched off (the base default).
    pub fn from_env() -> anyhow::Result<Option<Self>> {
        if !env_parse("IDEA_SCOUT_ENABLED", false) {
            return Ok(None);
        }
        let text = TextLimits {
            headline_chars: env_parse("IDEA_NEWS_HEADLINE_CHARS", 200),
            summary_chars: env_parse("IDEA_NEWS_SUMMARY_CHARS", 600),
        };
        let timeout = Duration::from_secs(env_parse("VENDOR_HTTP_TIMEOUT_SECS", 30));
        let trading_base = env_or(
            "ALPACA_TRADING_REST_URL",
            "https://paper-api.alpaca.markets",
        );
        let feed = match env_or("ALPACA_DATA_FEED", "sip")
            .to_ascii_lowercase()
            .as_str()
        {
            "sip" => Feed::Sip,
            "iex" => Feed::Iex,
            other => bail!("ALPACA_DATA_FEED={other:?}: expected sip or iex"),
        };
        let run_at = env_or("IDEA_SCAN_AT_ET", "17:00");
        let cfg = Self {
            core_api_url: env_or("CORE_API_URL", "http://core-api:8080")
                .trim_end_matches('/')
                .to_string(),
            service_token: secret("BOT_SERVICE_TOKEN")?,
            alpaca: AlpacaConfig {
                key_id: secret_pair_member("ALPACA_KEY_ID", "ALPACA_SECRET_KEY")?,
                secret_key: secret_pair_member("ALPACA_SECRET_KEY", "ALPACA_KEY_ID")?,
                data_base_url: env_or("ALPACA_DATA_REST_URL", "https://data.alpaca.markets"),
                trading_base_url: trading_base,
                feed,
                // Paper is ~200 req/min: one call per 300 ms stays under it.
                min_interval: ms("ALPACA_MIN_INTERVAL_MS", 300),
                timeout,
                connect_timeout: Duration::from_secs(env_parse("VENDOR_CONNECT_TIMEOUT_SECS", 10)),
                text,
            },
            massive: MassiveConfig {
                api_key: secret("MASSIVE_API_KEY")?,
                base_url: std::env::var("MASSIVE_BASE_URL").ok(),
                min_interval: ms("MASSIVE_MIN_INTERVAL_MS", 250),
                text,
            },
            finnhub: FinnhubConfig {
                api_key: secret("FINNHUB_API_KEY")?,
                base_url: std::env::var("FINNHUB_BASE_URL").ok(),
                // Free tier: 60/min.
                min_interval: ms("FINNHUB_MIN_INTERVAL_MS", 1_100),
                text,
            },
            fred: FredConfig {
                api_key: secret("FRED_API_KEY")?,
                base_url: std::env::var("FRED_BASE_URL").ok(),
                min_interval: ms("FRED_MIN_INTERVAL_MS", 600),
                timeout,
            },
            scan: ScanConfig {
                run_at_et: NaiveTime::parse_from_str(&run_at, "%H:%M")
                    .with_context(|| format!("IDEA_SCAN_AT_ET={run_at:?}: expected HH:MM"))?,
                top_n: env_parse("IDEA_SCAN_TOP_N", 5),
                movers_top: env_parse("IDEA_SCAN_MOVERS_TOP", 20),
                shortlist: env_parse("IDEA_SCAN_SHORTLIST", 40),
                bars_lookback: env_parse("IDEA_BARS_LOOKBACK", 80),
                min_price: dec("IDEA_MIN_PRICE", "1")?,
                min_avg_volume_20d: dec("IDEA_MIN_AVG_VOLUME_20D", "500000")?,
                max_spread_bps: dec("IDEA_MAX_SPREAD_BPS", "50")?,
                earnings_blackout_days: env_parse("IDEA_EARNINGS_BLACKOUT_DAYS", 2),
                earnings_lookahead_days: env_parse("IDEA_EARNINGS_LOOKAHEAD_DAYS", 14),
                news_days_back: env_parse("IDEA_NEWS_DAYS_BACK", 7),
                news_min_articles: env_parse("IDEA_NEWS_MIN_ARTICLES", 1),
                mover_bonus: dec("IDEA_MOVER_BONUS", "1000")?,
            },
            context: ContextConfig {
                poll: Duration::from_secs(env_parse("IDEA_CONTEXT_POLL_SECS", 30)),
                claim_limit: env_parse("IDEA_CONTEXT_CLAIM_LIMIT", 5),
                news_limit: env_parse("IDEA_NEWS_LIMIT", 8),
                macro_series: env_or("IDEA_MACRO_SERIES", "DFF,DGS10,DGS2,VIXCLS,CPIAUCSL,UNRATE")
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect(),
                macro_observations: env_parse("IDEA_MACRO_OBSERVATIONS", 5),
            },
        };
        cfg.validate()?;
        Ok(Some(cfg))
    }

    fn validate(&self) -> anyhow::Result<()> {
        let s = &self.scan;
        if s.top_n == 0 || s.shortlist < s.top_n {
            bail!(
                "IDEA_SCAN_SHORTLIST ({}) must be >= IDEA_SCAN_TOP_N ({}) > 0",
                s.shortlist,
                s.top_n
            );
        }
        if (s.bars_lookback as usize) < crate::screener::MIN_BARS_FOR_SIGNALS {
            bail!(
                "IDEA_BARS_LOOKBACK ({}) is below the screener's {}-bar floor",
                s.bars_lookback,
                crate::screener::MIN_BARS_FOR_SIGNALS
            );
        }
        if s.min_price <= Decimal::ZERO || s.max_spread_bps <= Decimal::ZERO {
            bail!("IDEA_MIN_PRICE and IDEA_MAX_SPREAD_BPS must be positive");
        }
        // The scout is a paper-default service like every other: a live
        // trading host is a values-file promotion, and asset lookups are the
        // only trading-host calls it makes (read-only).
        if !self.alpaca.trading_base_url.starts_with("https://") {
            bail!("ALPACA_TRADING_REST_URL must be https");
        }
        Ok(())
    }
}
