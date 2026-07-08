//! The strategy factory: analyst/debate/architect/critic roles via the LLM router. Prompts are hot-reloaded data files in prompts/. Phase 4.
//!
//! Phase 0: boots the shared service runtime (JSON tracing, Prometheus
//! /metrics, SNTP clock-drift monitor, /healthz + /readyz). No
//! service-specific routes yet — an empty binary that boots and is observable.
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::run("agent-runner").await
}
