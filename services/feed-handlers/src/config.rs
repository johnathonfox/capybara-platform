//! Feed-handler configuration, read from the environment. Credentials never
//! live in code or manifests (CLAUDE.md) — Alpaca keys come from env only, and
//! their absence is a soft state (the service still boots health-only), not a
//! hard failure.

use anyhow::Context;
use contracts::registry::{AssetClass, Registry};

/// The venue key equities resolve against in the instrument registry.
const VENUE: &str = "alpaca";

/// Alpaca market-data stream connection settings.
pub struct FeedConfig {
    /// Websocket URL. Defaults to the free IEX feed (phase 1 starts there).
    pub ws_url: String,
    pub api_key: String,
    pub api_secret: String,
    /// Redpanda/Kafka bootstrap servers for the produced trades.
    pub brokers: String,
    /// Raw-payload capture: if set (`CAPTURE_PATH`), every vendor text frame
    /// is teed to this NDJSON file before decoding. Unset = capture disabled.
    pub capture_path: Option<String>,
}

impl FeedConfig {
    /// Load from env. Errors if the Alpaca credentials are absent, which the
    /// caller treats as "run health-only" rather than crashing the pod. Var
    /// names follow the project convention (`ALPACA_*`), not the alpaca-py
    /// `APCA_*` defaults.
    pub fn from_env() -> anyhow::Result<Self> {
        // Feed segment: "iex" (free, phase-1 default) or "sip". A full
        // ALPACA_STREAM_URL, if set, overrides the derived URL.
        let feed = common::config::env_or("ALPACA_DATA_FEED", "iex");
        Ok(Self {
            ws_url: common::config::env_or(
                "ALPACA_STREAM_URL",
                &format!("wss://stream.data.alpaca.markets/v2/{feed}"),
            ),
            api_key: std::env::var("ALPACA_KEY_ID").context("ALPACA_KEY_ID not set")?,
            api_secret: std::env::var("ALPACA_SECRET_KEY").context("ALPACA_SECRET_KEY not set")?,
            brokers: common::config::env_or("KAFKA_BROKERS", "localhost:9092"),
            capture_path: std::env::var("CAPTURE_PATH").ok(),
        })
    }
}

/// The equity venue symbols to demand from Alpaca: every `us_equity`
/// instrument's `alpaca` venue symbol, in registry order. This is the full
/// demanded set that must be re-subscribed after every reconnect (LESSONS §2).
pub fn demanded_symbols(registry: &Registry) -> Vec<String> {
    registry
        .iter()
        .filter(|inst| inst.asset_class == AssetClass::UsEquity)
        .filter_map(|inst| inst.venues.get(VENUE).map(|v| v.symbol.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demands_only_equity_alpaca_symbols() {
        let registry = Registry::load_default().unwrap();
        let mut symbols = demanded_symbols(&registry);
        symbols.sort();
        // AAPL + SPY are the us_equity instruments; BTC/ETH are crypto, excluded.
        assert_eq!(symbols, vec!["AAPL".to_string(), "SPY".to_string()]);
    }
}
