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
}

impl FeedConfig {
    /// Load from env. Errors if the Alpaca credentials are absent, which the
    /// caller treats as "run health-only" rather than crashing the pod.
    pub fn from_env() -> anyhow::Result<Self> {
        Ok(Self {
            ws_url: common::config::env_or(
                "ALPACA_STREAM_URL",
                "wss://stream.data.alpaca.markets/v2/iex",
            ),
            api_key: std::env::var("APCA_API_KEY_ID").context("APCA_API_KEY_ID not set")?,
            api_secret: std::env::var("APCA_API_SECRET_KEY")
                .context("APCA_API_SECRET_KEY not set")?,
            brokers: common::config::env_or("KAFKA_BROKERS", "localhost:9092"),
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
