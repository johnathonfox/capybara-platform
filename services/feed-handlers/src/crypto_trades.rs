//! The Alpaca crypto market-data feed task: connect to the crypto websocket,
//! subscribe to BTC/ETH trades, and stream them onto `md.trades.v1` via the
//! shared `run_stream` core. Crypto frames share the exact `{"T":"t",...}`
//! shape of equity trades and the registry maps `"BTC/USD" -> BTC-USD.X` under
//! the `alpaca` venue, so `decode_trade_batch` normalizes them unchanged.

use std::sync::Arc;

use contracts::proto::market::Source;
use contracts::registry::Registry;

use crate::config::{crypto_symbols, CryptoTradesConfig};
use crate::stream::{run_stream, StreamParams};

/// The capture-file provenance tag for crypto frames (distinct from the equity
/// feed's "alpaca" tag so mixed capture files are separable). Registry
/// resolution still uses the `alpaca` venue key inside `decode_trade_batch`.
const CAPTURE_SOURCE: &str = "alpaca_crypto";

fn build_params(
    config: CryptoTradesConfig,
    registry: &Registry,
    subscribed: Option<crate::ready::Subscribed>,
) -> StreamParams {
    StreamParams {
        ws_url: config.ws_url,
        api_key: config.api_key,
        api_secret: config.api_secret,
        brokers: config.brokers,
        capture_path: config.capture_path,
        capture_source: CAPTURE_SOURCE.to_string(),
        source: Source::AlpacaCrypto as i32,
        symbols: crypto_symbols(registry, "alpaca"),
        subscribed,
        // Crypto is never followed (DECISIONS 23), and no prints are
        // counted on it (W8).
        followed: None,
        prints: None,
    }
}

/// Run the crypto feed forever (reconnect-with-backoff via `run_stream`). No
/// REST backfill today — crypto REST backfill is a separate endpoint (noted
/// follow-up), so the shared core is called with `None`.
pub async fn run(
    config: CryptoTradesConfig,
    registry: Arc<Registry>,
    subscribed: Option<crate::ready::Subscribed>,
) -> anyhow::Result<()> {
    let params = build_params(config, &registry, subscribed);
    run_stream(params, registry, None).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> CryptoTradesConfig {
        CryptoTradesConfig {
            ws_url: "wss://stream.data.alpaca.markets/v1beta3/crypto/us".to_string(),
            api_key: "k".to_string(),
            api_secret: "s".to_string(),
            brokers: "localhost:9092".to_string(),
            capture_path: None,
        }
    }

    #[test]
    fn build_params_demands_the_alpaca_crypto_symbols_and_crypto_url() {
        let registry = Registry::load_default().unwrap();
        let params = build_params(cfg(), &registry, None);
        assert_eq!(
            params.ws_url,
            "wss://stream.data.alpaca.markets/v1beta3/crypto/us"
        );
        assert_eq!(params.capture_source, "alpaca_crypto");
        assert_eq!(params.source, Source::AlpacaCrypto as i32);
        let mut symbols = params.symbols.clone();
        symbols.sort();
        assert_eq!(symbols, vec!["BTC/USD".to_string(), "ETH/USD".to_string()]);
    }
}
