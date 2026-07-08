//! Modular monolith: auth (MFA/TOTP), OMS, risk engine, portfolio. The ONLY path to the broker; client-side rate pacing; broker-side brackets. Phase 2.
//!
//! Phase 0: boots the shared service runtime (JSON tracing, Prometheus
//! /metrics, SNTP clock-drift monitor, /healthz + /readyz). No
//! service-specific routes yet — an empty binary that boots and is observable.
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::run("core-api").await
}
