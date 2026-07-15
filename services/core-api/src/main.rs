//! Modular monolith: OMS (B), risk engine (C), submission arm (D). The ONLY
//! path to the broker; client-side rate pacing; broker-side brackets. Phase 2.

use std::sync::Arc;

use core_api::oms;
use core_api::risk::context::RiskLimits;
use core_api::submit::{self, alpaca::TradingClient, config::SubmitConfig, SubmitState};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();

    let brokers = common::config::env_or("KAFKA_BROKERS", "localhost:9092");

    let pg = oms::db::PgConfig::from_env();
    let pool = match oms::db::connect(&pg).await {
        Ok(pool) => match oms::db::run_migrations(&pool).await {
            Ok(()) => Some(pool),
            Err(err) => {
                tracing::error!(error = %err, "migrations failed; OMS + submission disabled");
                None
            }
        },
        Err(err) => {
            tracing::error!(error = %err, "postgres connect failed; OMS + submission disabled (health only)");
            None
        }
    };

    // OMS consume loop (B).
    if let Some(pool) = pool.clone() {
        let brokers = brokers.clone();
        tokio::spawn(async move {
            if let Err(err) = oms::consume::run(brokers, pool).await {
                tracing::error!(error = %err, "OMS consume loop exited");
            }
        });
    }

    // Submission arm (D) — only when enabled, creds present, and DB up.
    let extra = match (pool, SubmitConfig::from_env()?) {
        (Some(pool), Some(cfg)) => {
            let registry = Arc::new(contracts::registry::Registry::load_default()?);
            let client = Arc::new(TradingClient::new(
                cfg.trading_base,
                cfg.data_base,
                cfg.key,
                cfg.secret,
                cfg.min_interval,
            ));
            let producer = Arc::new(bus::Producer::connect(&brokers)?);
            let state = SubmitState {
                pool,
                client,
                producer,
                registry,
                limits: RiskLimits {
                    max_notional: cfg.max_notional,
                    max_qty: cfg.max_qty,
                },
                max_quote_age_ns: cfg.max_quote_age_ns,
            };
            tracing::info!("submission arm ENABLED");
            submit::router(state)
        }
        _ => {
            tracing::info!("submission arm disabled");
            axum::Router::new()
        }
    };

    common::run_service("core-api", extra).await
}
