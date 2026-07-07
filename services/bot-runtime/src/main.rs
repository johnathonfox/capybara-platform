//! Executes registry-approved strategy specs via spec-engine at full tick rate. Orders go to core-api only; NetworkPolicy enforces it. Phase 3.
//!
//! Phase 0: boots the shared service runtime (JSON tracing, Prometheus
//! /metrics, SNTP clock-drift monitor, /healthz + /readyz). No
//! service-specific routes yet — an empty binary that boots and is observable.
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::run("bot-runtime").await
}
