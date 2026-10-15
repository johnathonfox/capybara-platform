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
        "strategy_runners_image_updated_total",
        "runners rolled onto a new bot-runtime image (each one restarts a bot)"
    );
    metrics::describe_gauge!(
        "strategy_runners_on_stale_image",
        "runners the controller could not roll onto the current image"
    );
    metrics::describe_counter!(
        "strategy_controller_errors_total",
        "reconcile passes that failed (retried next interval)"
    );
    // The liveness signal (R-BL6a). A gauge of "active strategies" cannot
    // distinguish a stopped loop from a genuinely empty registry; a monotonic
    // pass counter can, because it stops advancing.
    metrics::describe_counter!(
        "strategy_controller_reconcile_passes_total",
        "reconcile passes completed without error, idle passes included"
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
    // FALLBACK ONLY. The image a runner is actually created with is read from
    // the live bot-runtime Deployment each time one is created — see
    // `k8s::runner_image`. This value is used only when that Deployment cannot
    // be read, and its default is not pullable in a Tilt-built cluster.
    let fallback_image = common::config::env_or("BOT_RUNTIME_IMAGE", "capybara/bot-runtime:dev");
    let poll_secs = common::config::env_or("ACTIVE_POLL_SECS", "30");

    let pool = registry::connect().await?;
    let client = kube::Client::try_default().await?;
    let ns = k8s::namespace();
    tracing::info!(
        namespace = %ns,
        fallback_image = %fallback_image,
        ?interval,
        "strategy controller started"
    );

    tokio::spawn(async move {
        loop {
            if let Err(e) = reconcile_once(&pool, &client, &ns, &fallback_image, &poll_secs).await {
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
    fallback_image: &str,
    poll_secs: &str,
) -> anyhow::Result<()> {
    let active = registry::active_strategy_ids(pool).await?;
    let existing = k8s::list_managed(client, ns).await?;
    // Resolved on EVERY pass, including idle ones. It used to be resolved only
    // when there was something to create, which made the extra API call rare —
    // but it also meant a runner's image was decided once, at creation, and
    // never revisited. The live bot sat three days behind every rebuild that
    // way, invisibly, because a stale pod and a current one both report 1/1
    // Running. One GET per interval is the price of that not recurring.
    let template = k8s::runner_template(client, ns, fallback_image).await;
    let p = plan::plan(&active, &existing, &template);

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
        match k8s::create(
            client,
            ns,
            w,
            template.image.as_str(),
            template.config_map_for_create(),
            poll_secs,
        )
        .await
        {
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

    // Rolling a runner restarts a live trading bot, so each one is logged at
    // INFO with both images — "why did my bot restart at 03:00" should be
    // answerable from the log alone, not inferred from pod ages.
    let mut stale = 0usize;
    for u in &p.to_update {
        match k8s::update_image(
            client,
            ns,
            &u.wanted.deployment_name,
            &u.to,
            u.config_to.as_deref(),
        )
        .await
        {
            Ok(()) => {
                tracing::info!(
                    strategy_id = %u.wanted.strategy_id,
                    deployment = %u.wanted.deployment_name,
                    from = u.from.as_deref().unwrap_or("<unreadable>"),
                    to = %u.to,
                    config_from = u.config_from.as_deref().unwrap_or("<none>"),
                    config_to = u.config_to.as_deref().unwrap_or("<unchanged>"),
                    "rolling runner onto the current image and config"
                );
                metrics::counter!("strategy_runners_image_updated_total").increment(1);
            }
            Err(e) => {
                stale += 1;
                tracing::error!(
                    error = %e,
                    strategy_id = %u.wanted.strategy_id,
                    to = %u.to,
                    "could not roll runner onto the current image; it stays on the old one"
                );
            }
        }
    }
    // Steady-state non-zero means a runner is permanently behind. It is NOT the
    // same alert as `strategies_active_without_runner`: that bot is trading,
    // just on code nobody shipped on purpose.
    metrics::gauge!("strategy_runners_on_stale_image").set(stale as f64);

    // Logged on EVERY pass, an idle one included (R-BL6a). This used to be
    // wrapped in `if !to_create.is_empty() || !refused.is_empty()`, so a pass
    // over an empty registry was completely silent — and "reconciling
    // correctly with nothing to do" then looked exactly like "the loop is
    // dead". During R-BL6's cluster verification the controller had logged
    // nothing but NTP warnings for three days while sitting 1/1 Ready; it was
    // healthy, but establishing that took log archaeology.
    //
    // Deliberately `info`, not `debug`: at the default filter a `debug` line
    // is not emitted at all, which would leave the ambiguity exactly where it
    // was. One structured line per interval is the price of being able to
    // answer "is it alive?" with `kubectl logs --tail=1`.
    metrics::counter!("strategy_controller_reconcile_passes_total").increment(1);
    tracing::info!(
        active = active.len(),
        created = p.to_create.len() - still_missing,
        still_missing,
        rolled = p.to_update.len() - stale,
        stale,
        refused = p.refused.len(),
        "reconcile pass complete"
    );
    Ok(())
}
