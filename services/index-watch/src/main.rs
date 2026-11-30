//! index-watch: the tick loop beside a health server. Health-only unless
//! `INDEX_WATCH_ENABLED=true` (only the paper host's overlay sets it); armed
//! but missing a setting, it fails at boot by the variable's name.

use context_sources::alpaca::Alpaca;
use index_watch::config::WatchConfig;
use index_watch::core_api::CoreApi;
use index_watch::run::Watch;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();
    metrics::describe_counter!("index_watch_events_total", "new events core-api stored");
    metrics::describe_counter!("index_watch_news_total", "new news items core-api stored");
    metrics::describe_counter!(
        "index_watch_errors_total",
        "failed steps (retried next tick)"
    );

    match WatchConfig::from_env()? {
        None => tracing::info!("index-watch: disabled (INDEX_WATCH_ENABLED unset), health only"),
        Some(cfg) => {
            let core = CoreApi::new(&cfg.core_api_url, &cfg.service_token, cfg.core_timeout)?;
            let alpaca =
                Alpaca::new(&cfg.alpaca).map_err(|e| anyhow::anyhow!("alpaca client: {e}"))?;
            tracing::info!(
                constituents = cfg.constituents.len(),
                funds = ?cfg.funds,
                tick_secs = cfg.tick.as_secs(),
                weights_as_of = %cfg.weights_as_of,
                "index-watch: armed"
            );
            tokio::spawn(Watch::new(cfg, core, alpaca).run());
        }
    }
    common::run_service("index-watch", axum::Router::new()).await
}
