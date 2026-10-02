//! Submission-arm configuration. Env-gated: the write path is OFF unless
//! `SUBMIT_ENABLED=true`, so a restarted service never auto-arms broker writes
//! (mirrors feed-handlers `BROKER_STREAM_ENABLED`). No secrets in code.

use std::str::FromStr;
use std::time::Duration;

use anyhow::Context;
use rust_decimal::Decimal;

pub struct SubmitConfig {
    pub trading_base: String,
    pub data_base: String,
    pub key: String,
    pub secret: String,
    pub min_interval: Duration,
    /// Per-request timeout for every Alpaca REST call (`ALPACA_HTTP_TIMEOUT_SECS`).
    /// See `submit::alpaca::DEFAULT_HTTP_TIMEOUT_SECS` for the default and the
    /// trade-off behind it.
    pub http_timeout: Duration,
    /// TCP connect timeout for every Alpaca REST call
    /// (`ALPACA_CONNECT_TIMEOUT_SECS`). See
    /// `submit::alpaca::DEFAULT_CONNECT_TIMEOUT_SECS` for the default.
    pub http_connect_timeout: Duration,
    pub max_notional: Decimal,
    pub max_qty: Option<Decimal>,
    /// Max quote age (ns) before the freshness gate rejects. Defaults generously
    /// because slice D sources the quote from Alpaca's REST latest-quote endpoint,
    /// which lags several seconds (crypto especially) — a tight window would
    /// reject every order as stale. Tighten this once slice G's streaming
    /// last-value cache lands (sub-second quotes).
    pub max_quote_age_ns: i64,
    /// The daily-loss budget the overnight gap risk is measured against, as a
    /// percentage of account equity (`F-11`).
    ///
    /// Platform-level rather than per-spec, which is a DEVIATION from the F-11
    /// design and recorded as one: the submit path has no spec-by-strategy_id
    /// lookup, and adding one to the order path belongs in its own slice. A
    /// single value is strictly more conservative than a spec's own whenever it
    /// is the lower of the two.
    pub overnight_gap_kill_pct: rust_decimal::Decimal,
    /// TTL for the per-asset shortability cache. Assets rarely change their
    /// `shortable` flag, so a few minutes avoids a REST round-trip per order
    /// while staying fresh enough to pick up a broker reclassification.
    pub shortability_ttl: Duration,
    /// `SUBMIT_DYNAMIC_EQUITIES` (default off): whether an authenticated
    /// operator may open a US equity outside `instruments.yaml`, subject to
    /// the broker's listing (DECISIONS 20, PLAN A3). Exits never need it.
    pub dynamic_equities: bool,
    /// TTL for the shared open-orders read behind `GET /orders/working`
    /// (`WORKING_ORDERS_CACHE_TTL_MS`, default 1500; 0 disables). Short on
    /// purpose: it only has to collapse the burst of bots that all read on
    /// the same bar close. Placements invalidate it regardless of age.
    /// Refused above [`MAX_WORKING_ORDERS_CACHE_TTL_MS`]; see
    /// [`working_orders_cache_ttl`].
    pub working_orders_cache_ttl: Duration,
}

/// The longest `WORKING_ORDERS_CACHE_TTL_MS` core-api accepts: 10s.
///
/// The open-orders cache is per process, and core-api runs as several replicas
/// with no session affinity, so a placement through one replica does not
/// invalidate another's list. What keeps that harmless is margin: a bot reads
/// its working orders once per bar and the shortest spec timeframe is 1m, so a
/// list at most 10s old is always read after the bot's own previous placement,
/// a whole bar earlier (#154).
pub const MAX_WORKING_ORDERS_CACHE_TTL_MS: u64 = 10_000;

/// Validate `WORKING_ORDERS_CACHE_TTL_MS`. Anything above
/// [`MAX_WORKING_ORDERS_CACHE_TTL_MS`] is a configuration error: a TTL
/// approaching a bar's width would let one replica serve a list that predates a
/// placement made through another, and bring back the double entry.
pub fn working_orders_cache_ttl(ms: u64) -> anyhow::Result<Duration> {
    anyhow::ensure!(
        ms <= MAX_WORKING_ORDERS_CACHE_TTL_MS,
        "WORKING_ORDERS_CACHE_TTL_MS={ms} exceeds {MAX_WORKING_ORDERS_CACHE_TTL_MS}: the cache is \
         per replica, and only a TTL far below the shortest spec timeframe (1m) keeps a replica \
         from serving working orders that predate another replica's placement"
    );
    Ok(Duration::from_millis(ms))
}

impl SubmitConfig {
    pub fn from_env() -> anyhow::Result<Option<Self>> {
        if !common::config::env_parse("SUBMIT_ENABLED", false) {
            return Ok(None);
        }
        let max_qty = std::env::var("SUBMIT_MAX_QTY")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|s| Decimal::from_str(&s))
            .transpose()
            .context("SUBMIT_MAX_QTY not a decimal")?;
        Ok(Some(Self {
            trading_base: common::config::env_or(
                "ALPACA_TRADING_REST_URL",
                "https://paper-api.alpaca.markets",
            ),
            data_base: common::config::env_or(
                "ALPACA_DATA_REST_URL",
                "https://data.alpaca.markets",
            ),
            key: std::env::var("ALPACA_KEY_ID").context("ALPACA_KEY_ID not set")?,
            secret: std::env::var("ALPACA_SECRET_KEY").context("ALPACA_SECRET_KEY not set")?,
            min_interval: Duration::from_millis(common::config::env_parse(
                "REST_MIN_INTERVAL_MS",
                300u64,
            )),
            http_timeout: Duration::from_secs(common::config::env_parse(
                "ALPACA_HTTP_TIMEOUT_SECS",
                crate::submit::alpaca::DEFAULT_HTTP_TIMEOUT_SECS,
            )),
            http_connect_timeout: Duration::from_secs(common::config::env_parse(
                "ALPACA_CONNECT_TIMEOUT_SECS",
                crate::submit::alpaca::DEFAULT_CONNECT_TIMEOUT_SECS,
            )),
            max_notional: Decimal::from_str(&common::config::env_or(
                "SUBMIT_MAX_NOTIONAL",
                "25000",
            ))
            .context("SUBMIT_MAX_NOTIONAL not a decimal")?,
            max_qty,
            max_quote_age_ns: common::config::env_parse(
                "SUBMIT_MAX_QUOTE_AGE_NS",
                30_000_000_000i64,
            ),
            // Name kept for overlay compatibility; it now bounds the whole
            // asset-facts cache (listing + shortable), not shortability alone.
            shortability_ttl: Duration::from_secs(common::config::env_parse(
                "SUBMIT_SHORTABILITY_TTL_SECS",
                300u64,
            )),
            dynamic_equities: common::config::env_parse("SUBMIT_DYNAMIC_EQUITIES", false),
            working_orders_cache_ttl: working_orders_cache_ttl(common::config::env_parse(
                "WORKING_ORDERS_CACHE_TTL_MS",
                1500u64,
            ))?,
            // Matches the factory's own default `daily_loss_kill_pct` of 5, so
            // the platform bound and a typical spec agree unless deliberately
            // configured apart.
            overnight_gap_kill_pct: rust_decimal::Decimal::from(common::config::env_parse(
                "SUBMIT_OVERNIGHT_GAP_KILL_PCT",
                5u32,
            )),
        }))
    }
}

#[cfg(test)]
mod working_orders_cache_ttl_tests {
    use super::*;

    #[test]
    fn a_ttl_within_the_margin_is_accepted() {
        assert_eq!(working_orders_cache_ttl(0).unwrap(), Duration::ZERO);
        assert_eq!(
            working_orders_cache_ttl(1500).unwrap(),
            Duration::from_millis(1500)
        );
        assert_eq!(
            working_orders_cache_ttl(MAX_WORKING_ORDERS_CACHE_TTL_MS).unwrap(),
            Duration::from_secs(10)
        );
    }

    /// Per-replica caches stay safe only while far below a bar (#154).
    #[test]
    fn a_ttl_approaching_a_bar_is_refused() {
        let err = working_orders_cache_ttl(MAX_WORKING_ORDERS_CACHE_TTL_MS + 1).unwrap_err();
        assert!(err.to_string().contains("per replica"), "{err}");
        assert!(working_orders_cache_ttl(60_000).is_err());
    }
}
