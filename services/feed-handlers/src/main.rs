//! Vendor websockets -> normalized bus events. Phase 1 ships the Alpaca
//! equities trade feed: connect the IEX websocket, normalize frames through the
//! instrument registry, and produce `Trade`s onto `md.trades.v1` — with the
//! reconnect hardening carried from the legacy harvest (JSON-text handshake
//! under a timeout, fresh socket per retry, 1s→30s backoff that resets only on a
//! clean connect, full resubscribe after every reconnect). See `stream.rs`.
//!
//! Alongside the feed it runs the shared service runtime (JSON tracing,
//! Prometheus `/metrics`, SNTP clock-drift in `/healthz` + `/readyz`). With no
//! Alpaca credentials (dev/CI) the feed is disabled and the service boots
//! health-only rather than crashing the pod.

mod backoff;
mod config;
mod protocol;
mod stream;

use std::sync::Arc;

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
            tracing::warn!(error = %err, "alpaca credentials absent; feed disabled (health only)");
        }
    }

    common::run("feed-handlers").await
}
