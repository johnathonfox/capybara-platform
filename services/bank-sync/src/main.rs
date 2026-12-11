//! bank-sync binary: health always; the API and the sync timer only when
//! `BANK_SYNC_ENABLED=true`.

use secrecy::ExposeSecret;
use std::sync::Arc;

use anyhow::Context;
use bank_sync::bank::Plaid;
use bank_sync::config::Config;
use bank_sync::seal::Sealer;
use bank_sync::sync::Syncer;
use bank_sync::{db, http};

fn describe_metrics() {
    metrics::describe_counter!(
        "bank_sync_items_synced_total",
        "item syncs that stored balances"
    );
    metrics::describe_counter!("bank_sync_item_errors_total", "item syncs that failed");
    metrics::describe_counter!("bank_sync_runs_total", "scheduled sync passes");
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let Some(cfg) = Config::from_env()? else {
        common::telemetry::init();
        tracing::info!("bank-sync disabled (BANK_SYNC_ENABLED is not true)");
        return common::run("bank-sync").await;
    };
    describe_metrics();
    common::server::run_service_deferred("bank-sync", move || async move {
        // Postgres may come up after this pod on a host reboot: wait for it
        // rather than boot health-only for good (O-3, common::startup).
        let pool = common::startup::connect_until_ready("postgres", || async {
            db::ensure_database(&cfg.pg)
                .await
                .context("ensure banking database")?;
            db::connect(&cfg.pg)
                .await
                .context("connect banking database")
        })
        .await;
        db::migrate(&pool).await.context("banking migrations")?;
        let syncer = Syncer {
            pool,
            bank: Arc::new(Plaid::new(&cfg)?),
            sealer: Arc::new(Sealer::new(&cfg.token_key)),
        };
        tracing::info!(
            plaid_env = cfg.plaid_env.as_str(),
            products = ?cfg.plaid_products,
            every_secs = cfg.sync_every.as_secs(),
            client_id = %bank_sync::config::key_shape(cfg.plaid_client_id.expose_secret()),
            secret = %bank_sync::config::key_shape(cfg.plaid_secret.expose_secret()),
            "bank-sync armed"
        );
        let timer = syncer.clone();
        let every = cfg.sync_every;
        tokio::spawn(async move {
            loop {
                match timer.sync_all().await {
                    Ok((items, failed)) => tracing::info!(items, failed, "sync pass done"),
                    Err(e) => tracing::error!(error = %e, "sync pass failed"),
                }
                metrics::counter!("bank_sync_runs_total").increment(1);
                tokio::time::sleep(every).await;
            }
        });
        Ok(http::router(syncer, cfg.api_token))
    })
    .await
}
