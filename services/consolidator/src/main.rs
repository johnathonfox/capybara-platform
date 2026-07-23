//! Market-data consolidation: derive reference series from the raw bus AND
//! durably sink market data into TimescaleDB. Phase 1 ships the bar aggregator
//! (`md.trades.v1` -> 1m bars -> `md.bars.1m.v1`, see `aggregate.rs`), the
//! crypto global-mid task (`md.quotes.v1` -> `md.crypto_mid.v1`, see
//! `crypto_mid.rs`), and the Timescale writer (all `md.*` topics ->
//! hypertables, see `persist.rs`).
//!
//! Alongside its consumers it runs the shared service runtime (JSON tracing,
//! Prometheus `/metrics`, SNTP clock-drift in `/healthz` + `/readyz`).

mod aggregate;
mod crypto_mid;

use consolidator::{db, persist};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();
    let brokers = common::config::env_or("KAFKA_BROKERS", "localhost:9092");

    // Bar aggregator.
    {
        let brokers = brokers.clone();
        tokio::spawn(async move {
            if let Err(err) = aggregate::run(brokers).await {
                tracing::error!(error = %err, "bar aggregation task exited");
            }
        });
    }

    // Crypto global-mid task (venue quotes -> md.crypto_mid.v1). Independent
    // of the bar aggregator; both read md.quotes.v1 / md.trades.v1 concurrently.
    {
        let brokers = brokers.clone();
        tokio::spawn(async move {
            if let Err(err) = crypto_mid::run(brokers).await {
                tracing::error!(error = %err, "crypto-mid task exited");
            }
        });
    }

    // Timescale writer. If Postgres is unreachable at boot the service still
    // serves health (writer disabled), mirroring feed-handlers without creds.
    let pg = db::PgConfig::from_env();
    // The consolidator owns the market-data database; create it if a fresh
    // cluster hasn't provisioned it yet. A failure here (Postgres down) is
    // logged and falls through to `connect`, which disables the writer.
    if let Err(err) = db::ensure_database(&pg).await {
        tracing::warn!(error = %err, "could not ensure market-data database exists");
    }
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
