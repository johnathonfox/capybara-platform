//! Modular monolith: auth (MFA/TOTP), OMS, risk engine, portfolio. The ONLY path
//! to the broker; client-side rate pacing; broker-side brackets. Phase 2.
//!
//! Phase 2 slice B ships the OMS: consume `broker.order_updates.v1`, project the
//! authoritative per-order state machine into Postgres, and emit
//! `orders.OrderEvent` on `oms.order_events.v1`. If Postgres is unreachable at
//! boot the service still serves health (OMS disabled), mirroring the
//! consolidator/feed-handlers soft-fail. Risk (C), submission (D), and auth (F)
//! land in later slices.

use core_api::oms;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();
    let brokers = common::config::env_or("KAFKA_BROKERS", "localhost:9092");

    let pg = oms::db::PgConfig::from_env();
    match oms::db::connect(&pg).await {
        Ok(pool) => match oms::db::run_migrations(&pool).await {
            Ok(()) => {
                let brokers = brokers.clone();
                tokio::spawn(async move {
                    if let Err(err) = oms::consume::run(brokers, pool).await {
                        tracing::error!(error = %err, "OMS consume loop exited");
                    }
                });
            }
            Err(err) => tracing::error!(error = %err, "migrations failed; OMS disabled"),
        },
        Err(err) => {
            tracing::error!(error = %err, "postgres connect failed; OMS disabled (health only)")
        }
    }

    common::run("core-api").await
}
