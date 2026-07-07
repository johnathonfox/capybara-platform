//! Coinbase/Kraken/Binance -> size-weighted global mid + venue deviation vs the Alpaca crypto quote -> md.crypto_mid.v1. Phase 1.
//!
//! Phase 0: boots the shared service runtime (JSON tracing, Prometheus
//! /metrics, SNTP clock-drift monitor, /healthz + /readyz). No
//! service-specific routes yet — an empty binary that boots and is observable.
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::run("consolidator").await
}
