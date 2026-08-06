//! The reconcile loop (`R-BL6`).
//!
//! Read the registry, list what we manage, create what is missing, sleep.
//! Nothing is ever deleted — see `k8s`'s module docs and the RBAC.
//!
//! The loop never exits on a transient failure. A controller that dies because
//! Postgres blinked stops reconciling silently, which is the same class of
//! failure it exists to prevent.

use std::time::Duration;

use strategy_controller::{k8s, plan, registry};

/// How often to reconcile. Generous on purpose: a strategy activation that
/// takes up to a minute to produce a pod is fine, and a tight loop would hammer
/// the API server for a set that changes a few times a week.
const DEFAULT_INTERVAL_SECS: u64 = 30;

fn describe_metrics() {
    metrics::describe_gauge!(
        "strategies_active_without_runner",
        "strategies active in the registry with no Deployment after a reconcile pass"
    );
    metrics::describe_gauge!(
        "strategies_refused_unsafe_name",
        "active strategies whose id cannot become a Kubernetes object name"
    );
    metrics::describe_counter!(
        "strategy_runners_created_total",
        "bot-runtime Deployments created by the controller"
    );
    metrics::describe_counter!(
        "strategy_controller_errors_total",
        "reconcile passes that failed (retried next interval)"
    );
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();
    describe_metrics();

    let interval = Duration::from_secs(common::config::env_parse(
        "RECONCILE_INTERVAL_SECS",
        DEFAULT_INTERVAL_SECS,
    ));
    let image = common::config::env_or("BOT_RUNTIME_IMAGE", "capybara/bot-runtime:dev");
    let poll_secs = common::config::env_or("ACTIVE_POLL_SECS", "30");

    let pool = registry::connect().await?;
    let client = kube::Client::try_default().await?;
    let ns = k8s::namespace();
    tracing::info!(namespace = %ns, image = %image, ?interval, "strategy controller started");

    tokio::spawn(async move {
        loop {
            if let Err(e) = reconcile_once(&pool, &client, &ns, &image, &poll_secs).await {
                // Contained: log, meter, retry next interval. Never fatal.
                tracing::error!(error = %e, "reconcile failed; retrying next interval");
                metrics::counter!("strategy_controller_errors_total").increment(1);
            }
            tokio::time::sleep(interval).await;
        }
    });

    common::run("strategy-controller").await
}

async fn reconcile_once(
    pool: &sqlx::PgPool,
    client: &kube::Client,
    ns: &str,
    image: &str,
    poll_secs: &str,
) -> anyhow::Result<()> {
    let active = registry::active_strategy_ids(pool).await?;
    let existing = k8s::list_managed(client, ns).await?;
    let p = plan::plan(&active, &existing);

    metrics::gauge!("strategies_refused_unsafe_name").set(p.refused.len() as f64);
    for (id, why) in &p.refused {
        // Loud, every pass: this strategy will never run until it is renamed,
        // and a once-only warning would scroll away and be forgotten.
        tracing::error!(
            strategy_id = %id, reason = %why,
            "strategy cannot get a runner: its id is not a valid Kubernetes name"
        );
    }

    let mut still_missing = 0usize;
    for w in &p.to_create {
        match k8s::create(client, ns, w, image, poll_secs).await {
            Ok(true) => {
                tracing::info!(
                    strategy_id = %w.strategy_id, deployment = %w.deployment_name,
                    "created runner"
                );
                metrics::counter!("strategy_runners_created_total").increment(1);
            }
            Ok(false) => tracing::debug!(
                deployment = %w.deployment_name,
                "runner already existed (raced); nothing to do"
            ),
            Err(e) => {
                still_missing += 1;
                tracing::error!(
                    error = %e, strategy_id = %w.strategy_id,
                    "could not create runner; strategy is ACTIVE but NOT RUNNING"
                );
            }
        }
    }

    // The number worth alerting on. A non-zero steady state means a strategy
    // the operator activated is not trading and the controller cannot fix it.
    metrics::gauge!("strategies_active_without_runner").set(still_missing as f64);

    if !p.to_create.is_empty() || !p.refused.is_empty() {
        tracing::info!(
            active = active.len(),
            created = p.to_create.len() - still_missing,
            still_missing,
            refused = p.refused.len(),
            "reconcile pass complete"
        );
    }
    Ok(())
}
