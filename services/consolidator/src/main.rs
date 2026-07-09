//! Market-data consolidation: derive reference series from the raw bus AND
//! durably sink market data into TimescaleDB. Phase 1 ships the bar aggregator
//! (`md.trades.v1` -> 1m bars -> `md.bars.1m.v1`, see `aggregate.rs`) and the
//! Timescale writer (all `md.*` topics -> hypertables, see `persist.rs`); the
//! crypto consolidator lands later in phase 1.
//!
//! Alongside its consumers it runs the shared service runtime (JSON tracing,
//! Prometheus `/metrics`, SNTP clock-drift in `/healthz` + `/readyz`).

mod aggregate;

use consolidator::{db, persist};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();
    let brokers = common::config::env_or("KAFKA_BROKERS", "localhost:9092");

    // Bar aggregator (existing).
    {
        let brokers = brokers.clone();
        tokio::spawn(async move {
            if let Err(err) = aggregate::run(brokers).await {
                tracing::error!(error = %err, "bar aggregation task exited");
            }
        });
    }

    // Timescale writer. If Postgres is unreachable at boot the service still
    // serves health (writer disabled), mirroring feed-handlers without creds.
    let pg = db::PgConfig::from_env();
    match db::connect(&pg).await {
        Ok(pool) => match db::run_migrations(&pool).await {
            Ok(()) => persist::spawn_all(&brokers, pool, persist::BatchConfig::from_env()),
            Err(err) => {
                tracing::error!(error = %err, "migrations failed; timescale writer disabled")
            }
        },
        Err(err) => {
            tracing::error!(error = %err, "postgres connect failed; timescale writer disabled")
        }
    }

    common::run("consolidator").await
}
