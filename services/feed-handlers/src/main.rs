//! Vendor websockets -> normalized bus events (JSON-text handshakes with timeouts, bounded backoff, full resubscribe after reconnect, REST gap backfill, raw-frame NDJSON capture). Phase 1.
//!
//! Phase 0: boots the shared service runtime (JSON tracing, Prometheus
//! /metrics, SNTP clock-drift monitor, /healthz + /readyz). No
//! service-specific routes yet — an empty binary that boots and is observable.
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::run("feed-handlers").await
}
