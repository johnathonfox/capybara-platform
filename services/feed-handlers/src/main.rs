//! Vendor websockets -> normalized bus events. Phase 1 ships the Alpaca
//! equities trade feed: connect the IEX websocket, normalize frames through the
//! instrument registry, and produce `Trade`s onto `md.trades.v1` — with the
//! reconnect hardening carried from the legacy harvest (JSON-text handshake
//! under a timeout, fresh socket per retry, 1s→30s backoff that resets only on a
//! clean connect, full resubscribe after every reconnect). See `stream.rs`.
//!
//! Alongside the equities feed, R3c adds crypto venue feeds (Coinbase, Kraken,
//! Binance public market data — no auth) producing `Quote`s onto
//! `md.quotes.v1`. Each enabled venue (`CRYPTO_VENUES`) runs as its own
//! reconnect-with-backoff task, same hardening pattern. See `crypto.rs`.
//!
//! Alongside the feeds it runs the shared service runtime (JSON tracing,
//! Prometheus `/metrics`, SNTP clock-drift in `/healthz` + `/readyz`). With no
//! Alpaca credentials (dev/CI) the equities feed is disabled and the service
//! boots health-only rather than crashing the pod; crypto is independent of
//! Alpaca credentials and controlled solely by `CRYPTO_VENUES`.

mod backfill;
mod backoff;
mod broker_stream;
mod config;
mod crypto;
mod crypto_trades;
mod liveness;
mod stream;

use std::sync::Arc;

use bus::Producer;
use contracts::registry::Registry;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();

    let registry = Arc::new(Registry::load_default()?);

    match config::FeedConfig::from_env() {
        Ok(config) => {
            let registry = registry.clone();
            tokio::spawn(async move {
                if let Err(err) = stream::run(config, registry).await {
                    tracing::error!(error = %err, "feed task exited");
                }
            });
        }
        Err(err) => {
            tracing::warn!(error = %err, "equity feed config unusable (credentials or ALPACA_DATA_FEED); feed disabled (health only)");
        }
    }

    spawn_broker_stream(&registry);
    spawn_crypto_venues(&registry);
    spawn_crypto_trades(&registry);

    common::run("feed-handlers").await
}

/// Spawn the Alpaca trading `/stream` order-update feed (sub-project A) when it
/// is both enabled (`BROKER_STREAM_ENABLED`) and credentialed. Disabled by
/// default so an operator stop survives a restart (LESSONS §2); enabled-but-
/// uncredentialed is a misconfiguration we log and skip rather than crash on.
fn spawn_broker_stream(registry: &Arc<Registry>) {
    match config::BrokerStreamConfig::from_env() {
        Ok(Some(config)) => {
            let registry = registry.clone();
            tokio::spawn(async move {
                if let Err(err) = broker_stream::run(config, registry).await {
                    tracing::error!(error = %err, "broker stream task exited");
                }
            });
        }
        Ok(None) => tracing::info!("BROKER_STREAM_ENABLED off; broker order feed disabled"),
        Err(err) => {
            tracing::warn!(error = %err, "broker stream enabled but credentials absent; disabled")
        }
    }
}

/// Spawn one reconnect-with-backoff task per enabled crypto venue
/// (`CRYPTO_VENUES`). Unset/empty = crypto disabled, so equities-only
/// deployments (today's default) are unaffected.
fn spawn_crypto_venues(registry: &Arc<Registry>) {
    let crypto_config = config::CryptoConfig::from_env();
    if crypto_config.venues.is_empty() {
        tracing::info!("CRYPTO_VENUES unset/empty; crypto feed disabled");
        return;
    }

    for venue in crypto_config.venues {
        let Some((spec, _default_url)) = crypto::lookup(&venue.name) else {
            tracing::warn!(venue = %venue.name, "unrecognized CRYPTO_VENUES entry; skipping");
            continue;
        };
        let symbols = config::crypto_symbols(registry, &venue.name);
        let producer = match Producer::connect(&crypto_config.brokers) {
            Ok(p) => p,
            Err(err) => {
                tracing::error!(venue = %venue.name, error = %err, "connect kafka producer failed; crypto venue skipped");
                continue;
            }
        };
        let registry = registry.clone();
        let ws_url = venue.ws_url;
        tokio::spawn(async move {
            crypto::run_venue(spec, ws_url, symbols, registry, producer).await;
        });
    }
}

/// Spawn the Alpaca crypto market-data feed when enabled (`ALPACA_CRYPTO_ENABLED`)
/// and credentialed. Disabled by default so an operator stop survives a restart
/// (LESSONS §2); enabled-but-uncredentialed is logged and skipped, not a crash.
fn spawn_crypto_trades(registry: &Arc<Registry>) {
    match config::CryptoTradesConfig::from_env() {
        Ok(Some(config)) => {
            let registry = registry.clone();
            tokio::spawn(async move {
                if let Err(err) = crypto_trades::run(config, registry).await {
                    tracing::error!(error = %err, "crypto trades feed task exited");
                }
            });
        }
        Ok(None) => tracing::info!("ALPACA_CRYPTO_ENABLED off; crypto trades feed disabled"),
        Err(err) => {
            tracing::warn!(error = %err, "crypto trades feed enabled but credentials absent; disabled")
        }
    }
}
