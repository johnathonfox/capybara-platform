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
mod checkpoint;
mod crypto_mid;

use consolidator::{db, persist, retention};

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

    // Timescale writer: self-heals if Postgres is unreachable at boot. Health
    // (`/healthz` `/readyz` `/metrics`, via `common::run` below) is served
    // immediately and unconditionally — this task runs concurrently and never
    // blocks `main`. On any failure it logs the attempt (no secrets) and
    // retries forever on a bounded exponential backoff (`db::backoff_delay`);
    // it never permanently disables the writer for the process lifetime.
    {
        let brokers = brokers.clone();
        tokio::spawn(connect_writer_with_backoff(brokers));
    }

    common::run("consolidator").await
}

/// Retry loop: `ensure_database` -> `connect` -> `run_migrations`, forever,
/// until all three succeed, then `persist::spawn_all` and return. Each
/// failure sleeps `db::backoff_delay(attempt)` before the next attempt so a
/// prolonged Postgres outage doesn't spin the loop or spam logs.
async fn connect_writer_with_backoff(brokers: String) {
    let pg = db::PgConfig::from_env();
    let mut attempt: u32 = 0;
    loop {
        // The consolidator owns the market-data database; create it if a
        // fresh cluster hasn't provisioned it yet. A failure here (e.g.
        // Postgres down) is logged and falls through to `connect`, which
        // independently reports and retries the same unreachable-Postgres
        // outcome.
        if let Err(err) = db::ensure_database(&pg).await {
            tracing::warn!(error = %err, attempt, "could not ensure market-data database exists");
        }

        match db::connect(&pg).await {
            Ok(pool) => match db::run_migrations(&pool).await {
                Ok(()) => {
                    tokio::spawn(apply_retention_with_backoff(pool.clone()));
                    persist::spawn_all(&brokers, pool, persist::BatchConfig::from_env());
                    tracing::info!(attempt, "timescale writer connected; migrations applied");
                    return;
                }
                Err(err) => {
                    tracing::error!(error = %err, attempt, "migrations failed; retrying timescale writer connect")
                }
            },
            Err(err) => {
                tracing::error!(error = %err, attempt, "postgres connect failed; retrying timescale writer connect")
            }
        }

        let delay = db::backoff_delay(attempt);
        tracing::warn!(
            delay_secs = delay.as_secs(),
            attempt,
            "timescale writer not yet connected; backing off before retry"
        );
        tokio::time::sleep(delay).await;
        attempt = attempt.saturating_add(1);
    }
}

/// Make the raw hypertables' retention match `MD_RETENTION_*_DAYS` (BACKLOG
/// `F-24`, `retention.rs`). Its own task, after the migrations, so a failure
/// is retried on the writer's backoff without ever holding up ingest.
async fn apply_retention_with_backoff(pool: sqlx::PgPool) {
    let plan = retention::plan_from_env();
    let mut attempt: u32 = 0;
    loop {
        match retention::apply(&pool, &plan).await {
            Ok(()) => return,
            Err(err) => {
                tracing::error!(error = %err, attempt, "market-data retention not applied; retrying")
            }
        }
        tokio::time::sleep(db::backoff_delay(attempt)).await;
        attempt = attempt.saturating_add(1);
    }
}
