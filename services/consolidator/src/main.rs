//! Market-data consolidation: derive reference series from the raw bus. Phase 1
//! ships the bar aggregator (`md.trades.v1` → 1m bars → `md.bars.1m.v1`, see
//! `aggregate.rs`); the crypto consolidator (Coinbase/Kraken/Binance →
//! size-weighted global mid + venue deviation → `md.crypto_mid.v1`) lands later
//! in phase 1.
//!
//! Alongside its consumers it runs the shared service runtime (JSON tracing,
//! Prometheus `/metrics`, SNTP clock-drift in `/healthz` + `/readyz`).

mod aggregate;
mod db;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();
    let brokers = common::config::env_or("KAFKA_BROKERS", "localhost:9092");

    tokio::spawn(async move {
        if let Err(err) = aggregate::run(brokers).await {
            tracing::error!(error = %err, "bar aggregation task exited");
        }
    });

    common::run("consolidator").await
}
