//! Modular monolith: OMS (B), risk engine (C), submission arm (D),
//! reconciliation (E). The ONLY path to the broker; one shared client-side
//! `RateGate` paces every outbound broker call. Phase 2.

use std::sync::Arc;
use std::time::Duration;

use core_api::oms;
use core_api::reconcile::config::ReconcileConfig;
use core_api::reconcile::sweep::{self, ReconcileDeps};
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
                tracing::error!(error = %err, "migrations failed; OMS + submission + reconcile disabled");
                None
            }
        },
        Err(err) => {
            tracing::error!(error = %err, "postgres connect failed; OMS + submission + reconcile disabled (health only)");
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

    let submit_cfg = SubmitConfig::from_env()?;
    let reconcile_cfg = ReconcileConfig::from_env()?;

    // One shared broker client (one RateGate) for D and E, built when either arm
    // is enabled and the DB is up. Creds come from SubmitConfig's env (the single
    // source of ALPACA_* + pacing); reconcile reuses it so pacing stays global.
    let extra = match pool {
        Some(pool) if submit_cfg.is_some() || reconcile_cfg.is_some() => {
            let registry = Arc::new(contracts::registry::Registry::load_default()?);
            let producer = Arc::new(bus::Producer::connect(&brokers)?);
            let client = build_client(&submit_cfg);

            // Reconciliation (E).
            if let Some(rc) = reconcile_cfg {
                let deps = ReconcileDeps {
                    pool: pool.clone(),
                    client: client.clone(),
                    producer: producer.clone(),
                    registry: registry.clone(),
                    lookback: rc.lookback,
                    pending_grace_ns: rc.pending_grace_ns,
                };
                let interval = rc.interval;
                tracing::info!("reconciliation ENABLED");
                tokio::spawn(async move { sweep::run(deps, interval).await });
            } else {
                tracing::info!("reconciliation disabled");
            }

            // Submission arm (D).
            match submit_cfg {
                Some(cfg) => {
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
                None => {
                    tracing::info!("submission arm disabled");
                    axum::Router::new()
                }
            }
        }
        _ => {
            tracing::info!("submission arm + reconciliation disabled");
            axum::Router::new()
        }
    };

    common::run_service("core-api", extra).await
}

/// Build the shared broker client from Alpaca env. When the submission arm is
/// configured its parsed creds/bases/pacing are used; otherwise reconcile-only
/// mode reads the same env directly with matching defaults.
fn build_client(submit_cfg: &Option<SubmitConfig>) -> Arc<TradingClient> {
    match submit_cfg {
        Some(cfg) => Arc::new(TradingClient::new(
            cfg.trading_base.clone(),
            cfg.data_base.clone(),
            cfg.key.clone(),
            cfg.secret.clone(),
            cfg.min_interval,
        )),
        None => Arc::new(TradingClient::new(
            common::config::env_or(
                "ALPACA_TRADING_REST_URL",
                "https://paper-api.alpaca.markets",
            ),
            common::config::env_or("ALPACA_DATA_REST_URL", "https://data.alpaca.markets"),
            std::env::var("ALPACA_KEY_ID").expect("ALPACA_KEY_ID not set (reconcile enabled)"),
            std::env::var("ALPACA_SECRET_KEY")
                .expect("ALPACA_SECRET_KEY not set (reconcile enabled)"),
            Duration::from_millis(common::config::env_parse("REST_MIN_INTERVAL_MS", 300u64)),
        )),
    }
}
