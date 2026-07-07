//! Client websocket fan-out: snapshot-then-stream from the Redis last-value cache, conflated deltas for humans, multiplexed channels. Phase 2.
//!
//! Phase 0: boots the shared service runtime (JSON tracing, Prometheus
//! /metrics, SNTP clock-drift monitor, /healthz + /readyz). No
//! service-specific routes yet — an empty binary that boots and is observable.
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::run("gateway").await
}
