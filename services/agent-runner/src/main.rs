//! The strategy factory: analyst/debate/architect/critic roles via the LLM router. Prompts are hot-reloaded data files in prompts/. Phase 4.
//!
//! Slice N: builds the router from env (mock by default; a real provider
//! requires `LLM_PROVIDER=<real>` + `LLM_LIVE_ENABLED=true` + its key — see
//! `crates/llm/src/gate.rs`) and serves health only. No agent jobs yet
//! (slice P).
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();

    let _router = agent_runner::router_boot::build_from_env()?;
    tracing::info!("agent-runner: router built; health-only boot (no agent jobs yet — slice P)");

    common::run("agent-runner").await
}
