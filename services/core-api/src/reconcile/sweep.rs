//! The reconcile sweep: fetch broker order truth, emit `RECONCILE` synthetics
//! for changed orders (B projects + dedups), and resolve stale `pending`
//! submission rows. Every failure is contained so the periodic loop never dies.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use sqlx::PgPool;

use contracts::registry::Registry;

use crate::reconcile::convert::rest_order_to_update;
use crate::reconcile::pending::{resolve_pending, PendingResolution};
use crate::submit::alpaca::TradingClient;
use crate::submit::db as sdb;

/// Max orders fetched per sweep. At manual-trading volume a single page always
/// suffices; a full page is logged (pagination is a documented follow-up).
const LIMIT: u32 = 500;

pub struct ReconcileDeps {
    pub pool: PgPool,
    pub client: Arc<TradingClient>,
    pub producer: Arc<bus::Producer>,
    pub registry: Arc<Registry>,
    pub lookback: Duration,
    pub pending_grace_ns: i64,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SweepStats {
    pub orders_seen: u64,
    pub updates_emitted: u64,
    pub pending_submitted: u64,
    pub pending_failed: u64,
}

/// Keep (emit) an order only if its `updated_at` is strictly newer than the
/// in-memory high-water mark seen this process lifetime. A fresh process starts
/// at 0 and re-emits the full lookback; B dedups either way — this only trims
/// redundant bus traffic within a run.
pub fn keep_update(update_ns: i64, watermark: i64) -> bool {
    update_ns > watermark
}

/// One reconcile pass. Never returns `Err` for per-order problems (those are
/// counted + skipped); only a total-fetch failure propagates so the loop can
/// back off and retry.
pub async fn reconcile_once(
    deps: &ReconcileDeps,
    watermark: &mut i64,
) -> anyhow::Result<SweepStats> {
    let now_ns = common::time::now_unix_ns();
    let after_ns = now_ns - deps.lookback.as_nanos() as i64;

    let orders = deps.client.list_orders(after_ns, LIMIT).await?;
    if orders.len() as u32 == LIMIT {
        metrics::counter!("reconcile_page_truncated_total").increment(1);
        tracing::warn!(limit = LIMIT, "reconcile fetch hit the page limit");
    }

    let mut stats = SweepStats::default();
    let mut broker_ids: HashMap<String, String> = HashMap::new();
    let mut max_seen = *watermark;

    for raw in &orders {
        stats.orders_seen += 1;

        // Presence map reflects broker truth for EVERY fetched order — even those
        // skipped for emission (unmapped status / no timestamp) still exist at the
        // broker, so a matching pending row must resolve Submitted, not Failed.
        if let Some(r) = crate::reconcile::convert::order_ref(raw.get()) {
            if !r.client_order_id.is_empty() {
                broker_ids.insert(r.client_order_id, r.id);
            }
        }

        let update = match rest_order_to_update(raw.get(), &deps.registry, now_ns) {
            Ok(Some(u)) => u,
            Ok(None) => {
                metrics::counter!("reconcile_skipped_status_total").increment(1);
                continue;
            }
            Err(err) => {
                metrics::counter!("reconcile_malformed_total").increment(1);
                tracing::warn!(error = %err, "skipping malformed reconcile order");
                continue;
            }
        };
        if update.instrument_id.is_empty() {
            metrics::counter!("reconcile_unknown_instrument_total").increment(1);
        }

        if !keep_update(update.ts_event_ns, *watermark) {
            continue;
        }
        max_seen = max_seen.max(update.ts_event_ns);

        match deps.producer.send(&update).await {
            Ok(()) => {
                stats.updates_emitted += 1;
                metrics::counter!("reconcile_updates_emitted").increment(1);
            }
            Err(err) => {
                metrics::counter!("reconcile_produce_errors_total").increment(1);
                tracing::warn!(error = %err, "reconcile produce failed");
            }
        }
    }
    *watermark = max_seen;

    // Stale-pending sweep against the same fetched truth.
    let present: HashSet<String> = broker_ids.keys().cloned().collect();
    match sdb::pending_submissions(&deps.pool).await {
        Ok(rows) => {
            for row in rows {
                match resolve_pending(
                    &row.client_order_id,
                    row.ts_submitted,
                    &present,
                    deps.pending_grace_ns,
                    now_ns,
                ) {
                    PendingResolution::Submitted => {
                        let broker_id = broker_ids
                            .get(&row.client_order_id)
                            .cloned()
                            .unwrap_or_default();
                        if let Err(err) =
                            sdb::mark_submitted(&deps.pool, &row.client_order_id, &broker_id, 200)
                                .await
                        {
                            tracing::error!(error = %err, "reconcile mark_submitted failed");
                        } else {
                            stats.pending_submitted += 1;
                            metrics::counter!("reconcile_pending_resolved", "outcome" => "submitted")
                                .increment(1);
                        }
                    }
                    PendingResolution::Failed => {
                        if let Err(err) =
                            sdb::mark_status(&deps.pool, &row.client_order_id, "failed", 0).await
                        {
                            tracing::error!(error = %err, "reconcile mark_status(failed) failed");
                        } else {
                            stats.pending_failed += 1;
                            metrics::counter!("reconcile_pending_resolved", "outcome" => "failed")
                                .increment(1);
                        }
                    }
                    PendingResolution::Leave => {}
                }
            }
        }
        Err(err) => tracing::error!(error = %err, "reconcile pending_submissions query failed"),
    }

    metrics::counter!("reconcile_sweeps_total").increment(1);
    metrics::counter!("reconcile_orders_seen").increment(stats.orders_seen);
    Ok(stats)
}

/// Periodic reconcile loop: sweep, then sleep. A failed sweep is logged and
/// retried next interval — the loop never dies. Runs one sweep immediately on
/// start (catches gaps accrued while the process was down).
pub async fn run(deps: ReconcileDeps, interval: Duration) {
    crate::submit::protect::describe_metrics();
    // The R-BL9 backstop shares this loop's interval and its broker client.
    let protect = crate::submit::protect::ProtectDeps {
        pool: deps.pool.clone(),
        client: deps.client.clone(),
        registry: deps.registry.clone(),
    };
    let mut watermark: i64 = 0;
    loop {
        match reconcile_once(&deps, &mut watermark).await {
            Ok(stats) => tracing::info!(?stats, "reconcile sweep complete"),
            Err(err) => {
                metrics::counter!("reconcile_fetch_errors_total").increment(1);
                tracing::error!(error = %err, "reconcile sweep failed; retrying next interval");
            }
        }

        // Unconditional, even when the reconcile fetch above failed. The two
        // are independent: reconcile repairs our RECORD of the past, while this
        // places protection a live position is missing RIGHT NOW. Skipping it
        // because an unrelated broker fetch failed would suppress the safety
        // net at exactly the moment the broker is misbehaving.
        // Logged whenever there was ANY candidate row, not only when something
        // was placed. A sweep that examines a live unprotected position and
        // decides to do nothing must not look identical to a sweep with no work
        // -- that ambiguity hid a real bug on 2026-08-04.
        let stats = crate::submit::protect::sweep_unprotected(&protect).await;
        if stats.wanted > 0 {
            tracing::info!(?stats, "unprotected-position sweep examined candidates");
        }

        tokio::time::sleep(interval).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_updates_newer_than_watermark_only() {
        assert!(keep_update(100, 50));
        assert!(!keep_update(50, 50)); // equal → already seen
        assert!(!keep_update(10, 50));
    }
}
