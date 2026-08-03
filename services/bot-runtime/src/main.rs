//! Executes a strategy spec via spec-engine at full tick rate. Orders go to
//! core-api only; NetworkPolicy enforces it. Phase 3, slice L.
//!
//! **It does not read the strategy registry**, despite what an earlier version
//! of this line said. The spec comes from `STRATEGY_SPEC_PATH`, a file — there
//! is no registry→execution bridge, and `STRATEGY_SPEC_PATH` is set in no
//! `deploy/k8s/overlays/` file, so every deployed bot-runtime health-only
//! boots and trades nothing. That gap is `R-BL5` in `docs/BACKLOG.md`; do not
//! infer from "approved" in the registry that anything runs.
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
    let mut engine = spec_engine::StrategyEngine::from_any(&any_spec)
        .map_err(|e| anyhow::anyhow!("invalid spec (engine): {e}"))?;

    tracing::info!(strategy_id = %cfg.strategy_id, spec_path = %cfg.strategy_spec_path, "bot-runtime booting with a loaded spec");

    let inputs = bot_runtime::spec_boot::spec_inputs(&any_spec);
    let client = bot_runtime::core_api_client::HttpCoreApiClient::new(
        cfg.core_api_url.clone(),
        cfg.bot_service_token.clone(),
    );
    let mut sink = bot_runtime::sink::HttpOrderSink::new(client.clone(), cfg.strategy_id.clone());

    let brokers = cfg.kafka_brokers.clone();
    let group = format!("bot-runtime-{}", cfg.strategy_id);
    tokio::spawn(async move {
        if let Err(e) = bot_runtime::driver::run_consumer_loop(
            &brokers,
            &group,
            inputs,
            &mut engine,
            &client,
            &mut sink,
        )
        .await
        {
            tracing::error!(error = %e, "bot-runtime consumer loop exited");
        }
    });

    common::run_service("bot-runtime", axum::Router::new()).await
}
