//! Executes registry-approved strategy specs via spec-engine at full tick
//! rate. Orders go to core-api only; NetworkPolicy enforces it. Phase 3,
//! slice L.
//!
//! One spec per process (matches the k8s deployment-per-strategy model).
//! `STRATEGY_SPEC_PATH` unset/empty -> health-only boot (mirrors how
//! consolidator/gateway/core-api degrade rather than crash when a dependency
//! is absent). A boot-time spec/config error aborts startup — fail fast, a
//! misconfigured bot must not run.

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();

    let cfg = match bot_runtime::config::from_env() {
        Some(cfg) => cfg,
        None => {
            tracing::info!("no spec configured; bot-runtime idle");
            return common::run_service("bot-runtime", axum::Router::new()).await;
        }
    };

    let spec_json = std::fs::read_to_string(&cfg.strategy_spec_path)
        .map_err(|e| anyhow::anyhow!("reading spec {}: {e}", cfg.strategy_spec_path))?;
    let any_spec =
        contracts::spec::parse_any(&spec_json).map_err(|e| anyhow::anyhow!("invalid spec: {e}"))?;
    bot_runtime::spec_boot::assert_live_safe(&any_spec)?;
    let _engine = spec_engine::StrategyEngine::from_any(&any_spec)
        .map_err(|e| anyhow::anyhow!("invalid spec (engine): {e}"))?;

    tracing::info!(strategy_id = %cfg.strategy_id, spec_path = %cfg.strategy_spec_path, "bot-runtime booting with a loaded spec");

    // Task 6/7/8/9 wire the bar consumer loop + core-api client + translation
    // here via tokio::spawn, driving `_engine`. Until then, serve health only
    // so this task's deliverable (boot gating) is independently verifiable.
    common::run_service("bot-runtime", axum::Router::new()).await
}
