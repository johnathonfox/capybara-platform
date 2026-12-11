//! The reconcile sweep: fetch broker order truth, emit `RECONCILE` synthetics
//! for changed orders (B projects + dedups), and resolve stale `pending`
//! submission rows. Every failure is contained so the periodic loop never dies.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use rust_decimal::Decimal;

use sqlx::PgPool;

use contracts::registry::Registry;

use crate::reconcile::convert::rest_order_to_update;
use crate::reconcile::pending::{resolve_pending, PendingResolution};
use crate::submit::alpaca::TradingClient;
use crate::submit::db as sdb;

/// Max orders fetched per sweep. At manual-trading volume a single page always
/// suffices; a full page is logged and counted (pagination is a documented
/// follow-up). A full page is also NOT treated as the whole truth: the fetch
/// is ascending from `after`, so what a full page drops is the NEWEST orders —
/// exactly the ones a `pending` submission is waiting on. Absence from a full
/// page therefore resolves nothing; the sweep confirms each such row by key.
const LIMIT: u32 = 500;

pub struct ReconcileDeps {
    pub pool: PgPool,
    pub client: Arc<TradingClient>,
    pub producer: Arc<bus::Producer>,
    pub registry: Arc<Registry>,
    pub lookback: Duration,
    pub pending_grace_ns: i64,
    /// Handed to the protection backstop's marketability check (#165).
    pub quote_cache: Option<redis::aio::MultiplexedConnection>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SweepStats {
    pub orders_seen: u64,
    pub updates_emitted: u64,
    pub pending_submitted: u64,
    pub pending_failed: u64,
    /// Recovered updates that could not be produced: fetched, never delivered.
    pub produce_errors: u64,
    /// The stale-pending query failed, so no pending row was resolved.
    pub pending_read_failed: bool,
    /// Pending rows the broker answered for whose update failed: still
    /// `pending`, though reconcile knows their fate.
    pub pending_write_errors: u64,
    /// The order fetch filled its page, so orders past the cut were not seen.
    /// Presence is still proven for what was seen; absence is proven for
    /// nothing, and stale pending rows were confirmed by key instead.
    pub page_truncated: bool,
    /// Stale pending rows absent from a full page that a per-key read then
    /// found at the broker (marked `submitted`) or did not (marked `failed`).
    pub pending_confirmed_by_key: u64,
    /// Stale pending rows absent from a full page whose per-key read failed:
    /// still `pending`, their fate unknown this pass.
    pub pending_unconfirmed: u64,
}

/// Max activity pages per sweep. At single-operator volume one or two pages
/// always suffice; hitting the cap is LOGGED, never silently truncated — a
/// bounded sweep that looks identical to a complete one is the exact ambiguity
/// that hid a real bug on 2026-08-04.
const ACTIVITY_PAGE_CAP: u32 = 20;

/// One full page, per the vendor cap documented on `list_activities`.
const ACTIVITY_PAGE_SIZE: usize = 100;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct AdjustmentStats {
    pub seen: u64,
    pub inserted: u64,
    pub skipped: u64,
    pub errors: u64,
    /// B5-BL9a: un-attributable cash fees recorded at the account level.
    /// Counted separately from `inserted` because they are a different KIND of
    /// fact -- one corrects a position, the other never can.
    pub costs_recorded: u64,
}

/// Ingest `CFEE` activities into `position_adjustments` (B5-BL9).
///
/// Never returns `Err`: a fetch failure is counted and logged so the periodic
/// loop retries next interval rather than dying.
pub async fn ingest_adjustments(deps: &ReconcileDeps) -> AdjustmentStats {
    let mut stats = ingest_activity_type(deps, "CFEE").await;
    // Equity regulatory pass-throughs (TAF/REG/CAT). Same walk, different
    // activity type: they carry no symbol and are often batched across trades,
    // so they can only ever be account-level (B5-BL9a).
    let fees = ingest_activity_type(deps, "FEE").await;
    stats.seen += fees.seen;
    stats.inserted += fees.inserted;
    stats.skipped += fees.skipped;
    stats.errors += fees.errors;
    stats.costs_recorded += fees.costs_recorded;
    stats
}

/// The `after` bound for the funding walk: earlier than any Alpaca account can
/// exist, i.e. no bound at all in practice.
///
/// **Deliberately NOT `deps.lookback`.** That window defaults to 24 hours and
/// exists to bound a walk over ORDERS, which are continuous. Funding is not:
/// this account's entire history is one `JNLC` row from 2026-03-26, so a 24h
/// window would report lifetime funding as zero forever — and an all-time P&L
/// computed against zero funding reads the whole account balance as profit.
/// A knob here would be a knob that silently makes the total wrong, so there
/// isn't one.
///
/// The cost of re-walking from inception every sweep is one page: journals are
/// rare, and `ON CONFLICT DO NOTHING` makes the re-read free.
const FUNDING_AFTER: &str = "2000-01-01T00:00:00Z";

/// What one walk over `SPLIT` activities did (F-43).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SplitStats {
    pub seen: u64,
    pub inserted: u64,
    pub skipped: u64,
    pub errors: u64,
}

/// The `after` bound for the split walk: none, like [`FUNDING_AFTER`] and for
/// the same reason. A split missed once leaves the position wrong for good,
/// and AMTD's 2026-10-19 legs were already older than the 24-hour lookback
/// the fee walk uses by the time a deploy could have read them. Splits are
/// rare, so re-reading from inception is one page.
const SPLITS_AFTER: &str = FUNDING_AFTER;

/// Ingest `SPLIT` activities into `position_adjustments` (F-43): each leg, as
/// signed, so `net_position` moves by what the broker's position moved.
pub async fn ingest_splits(deps: &ReconcileDeps) -> SplitStats {
    let mut stats = SplitStats::default();
    let mut page_token: Option<String> = None;

    for _ in 0..ACTIVITY_PAGE_CAP {
        let rows = match deps
            .client
            .list_activities("SPLIT", SPLITS_AFTER, page_token.as_deref())
            .await
        {
            Ok(r) => r,
            Err(e) => {
                metrics::counter!("split_fetch_errors_total").increment(1);
                tracing::error!(error = %e, "split ingest: fetch failed; retrying next interval");
                stats.errors += 1;
                return stats;
            }
        };
        if rows.is_empty() {
            return stats;
        }

        // Advanced across every row, skipped ones included, as in the other
        // walks: a page of unusable rows must not wedge the walk.
        let mut last_id: Option<String> = None;
        for raw in &rows {
            stats.seen += 1;
            if let Some(id) = crate::reconcile::activities::activity_id(raw.get()) {
                last_id = Some(id);
            }
            match crate::reconcile::activities::split_to_adjustment(raw, &deps.registry) {
                Ok(Some(a)) => {
                    match crate::submit::adjustments::insert_adjustment(&deps.pool, &a).await {
                        Ok(true) => {
                            stats.inserted += 1;
                            tracing::info!(
                                instrument_id = %a.instrument_id,
                                qty_delta = %a.qty_delta,
                                activity_id = %a.broker_activity_id,
                                "recorded split leg"
                            );
                        }
                        Ok(false) => stats.skipped += 1, // already ingested
                        Err(e) => {
                            stats.errors += 1;
                            tracing::error!(
                                error = %e,
                                activity_id = %a.broker_activity_id,
                                "split leg insert failed"
                            );
                        }
                    }
                }
                Ok(None) => stats.skipped += 1,
                Err(e) => {
                    stats.errors += 1;
                    metrics::counter!("split_parse_errors_total").increment(1);
                    tracing::warn!(error = %e, "skipping unusable SPLIT activity");
                }
            }
        }

        if rows.len() < ACTIVITY_PAGE_SIZE {
            return stats;
        }
        page_token = last_id;
        if page_token.is_none() {
            tracing::warn!("split ingest: no page token available; stopping early");
            return stats;
        }
    }
    tracing::warn!(cap = ACTIVITY_PAGE_CAP, "split ingest hit the page cap");
    stats
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct FundingStats {
    pub seen: u64,
    pub inserted: u64,
    pub skipped: u64,
    pub errors: u64,
    /// Journals we hold that this walk did NOT see. Must be zero; see
    /// [`funding_shortfall`].
    pub shortfall: u64,
}

/// How many recorded journals a completed walk failed to see.
///
/// The walk re-reads from account inception every sweep, and the broker never
/// un-journals cash, so a clean walk sees at least every journal already
/// recorded. Seeing fewer means the broker's answer contradicts our own ledger
/// -- an emptied page, a dropped filter, an SDK change under `list_activities`.
///
/// This is the ONLY signal for that failure. The walk logs only when it writes,
/// so a `[]` answer is otherwise silent, identical to the healthy steady state
/// (`seen: 1, skipped: 1` on this account). Proving the live walk on
/// 2026-09-10 took deleting the row to break that tie.
///
/// A walk that errored is excluded: it stopped early and has already been
/// reported, so a low `seen` there is expected rather than contradictory.
fn funding_shortfall(stats: &FundingStats, recorded: u64) -> u64 {
    if stats.errors > 0 {
        return 0;
    }
    recorded.saturating_sub(stats.seen)
}

/// Ingest `JNLC` journals into `account_funding` (`F-14a`), then check the walk
/// saw everything already recorded.
///
/// Never returns `Err`, like the adjustment walk: a fetch failure is counted
/// and logged so the periodic loop retries rather than dying.
pub async fn ingest_funding(deps: &ReconcileDeps) -> FundingStats {
    let mut stats = walk_funding(deps).await;
    match crate::submit::account_funding::recorded_count(&deps.pool).await {
        Ok(recorded) => stats.shortfall = funding_shortfall(&stats, recorded),
        Err(e) => {
            stats.errors += 1;
            tracing::error!(error = %e, "funding ingest: could not count recorded journals");
        }
    }
    if stats.shortfall > 0 {
        metrics::counter!("funding_walk_shortfall_total").increment(1);
        tracing::warn!(
            funding = ?stats,
            "funding walk saw fewer journals than the ledger holds; the broker's answer is incomplete"
        );
    }
    stats
}

async fn walk_funding(deps: &ReconcileDeps) -> FundingStats {
    let mut stats = FundingStats::default();
    let mut page_token: Option<String> = None;

    for _ in 0..ACTIVITY_PAGE_CAP {
        let rows = match deps
            .client
            .list_activities("JNLC", FUNDING_AFTER, page_token.as_deref())
            .await
        {
            Ok(r) => r,
            Err(e) => {
                metrics::counter!("funding_fetch_errors_total").increment(1);
                tracing::error!(error = %e, "funding ingest: fetch failed; retrying next interval");
                stats.errors += 1;
                return stats;
            }
        };
        if rows.is_empty() {
            return stats;
        }

        // Advanced across every row, skipped ones included -- same reason as the
        // adjustment walk: a page of unusable rows must not wedge the walk.
        let mut last_id: Option<String> = None;
        for raw in &rows {
            stats.seen += 1;
            if let Some(id) = crate::reconcile::activities::activity_id(raw.get()) {
                last_id = Some(id);
            }
            match crate::reconcile::activities::jnlc_to_funding(raw) {
                Ok(Some(f)) => {
                    match crate::submit::account_funding::insert_funding(&deps.pool, &f).await {
                        Ok(true) => {
                            stats.inserted += 1;
                            tracing::info!(
                                net_amount = %f.net_amount,
                                activity_id = %f.broker_activity_id,
                                "recorded account funding"
                            );
                        }
                        Ok(false) => stats.skipped += 1, // already ingested
                        Err(e) => {
                            stats.errors += 1;
                            tracing::error!(error = %e, "funding insert failed");
                        }
                    }
                }
                Ok(None) => stats.skipped += 1,
                Err(e) => {
                    stats.errors += 1;
                    metrics::counter!("funding_parse_errors_total").increment(1);
                    tracing::warn!(error = %e, "skipping unusable JNLC activity");
                }
            }
        }

        if rows.len() < ACTIVITY_PAGE_SIZE {
            return stats;
        }
        page_token = last_id;
        if page_token.is_none() {
            tracing::warn!("funding ingest: no page token available; stopping early");
            return stats;
        }
    }
    tracing::warn!(cap = ACTIVITY_PAGE_CAP, "funding ingest hit the page cap");
    stats
}

async fn ingest_activity_type(deps: &ReconcileDeps, activity_type: &str) -> AdjustmentStats {
    let mut stats = AdjustmentStats::default();
    let after = common::time::unix_ns_to_rfc3339(
        common::time::now_unix_ns() - deps.lookback.as_nanos() as i64,
    );

    let mut page_token: Option<String> = None;
    for _ in 0..ACTIVITY_PAGE_CAP {
        let rows = match deps
            .client
            .list_activities(activity_type, &after, page_token.as_deref())
            .await
        {
            Ok(r) => r,
            Err(e) => {
                metrics::counter!("adjustment_fetch_errors_total").increment(1);
                tracing::error!(error = %e, "adjustment ingest: fetch failed; retrying next interval");
                stats.errors += 1;
                return stats;
            }
        };
        if rows.is_empty() {
            return stats;
        }

        // Tracked across EVERY row, including skipped ones, so a page of
        // cash-leg rows still advances the walk.
        let mut last_id: Option<String> = None;
        for raw in &rows {
            stats.seen += 1;
            if let Some(id) = crate::reconcile::activities::activity_id(raw.get()) {
                last_id = Some(id);
            }
            match crate::reconcile::activities::cfee_to_adjustment(raw, &deps.registry) {
                // Skipped by the ADJUSTMENT path means "no symbol", which is
                // exactly the un-attributable cash leg (B5-BL9a). It is a real
                // cost, so record it account-wide rather than drop it -- but
                // never against a strategy, because nothing in the row says
                // which one.
                Ok(None) => {
                    stats.skipped += 1;
                    match crate::reconcile::activities::activity_to_account_cost(raw, activity_type)
                    {
                        Ok(Some(cost)) => {
                            match crate::submit::account_costs::insert_cost(&deps.pool, &cost).await
                            {
                                Ok(true) => stats.costs_recorded += 1,
                                Ok(false) => {}
                                Err(e) => {
                                    stats.errors += 1;
                                    tracing::error!(error = %e, "account cost insert failed");
                                }
                            }
                        }
                        Ok(None) => {}
                        Err(e) => {
                            stats.errors += 1;
                            tracing::warn!(error = %e, "skipping unusable cash fee");
                        }
                    }
                }
                Ok(Some(a)) => {
                    match crate::submit::adjustments::insert_adjustment(&deps.pool, &a).await {
                        Ok(true) => {
                            stats.inserted += 1;
                            tracing::info!(
                                instrument_id = %a.instrument_id,
                                qty_delta = %a.qty_delta,
                                activity_id = %a.broker_activity_id,
                                "recorded in-kind fee adjustment"
                            );
                        }
                        Ok(false) => stats.skipped += 1, // already ingested
                        Err(e) => {
                            stats.errors += 1;
                            tracing::error!(
                                error = %e,
                                activity_id = %a.broker_activity_id,
                                "adjustment insert failed"
                            );
                        }
                    }
                }
                Err(e) => {
                    stats.errors += 1;
                    metrics::counter!("adjustment_parse_errors_total").increment(1);
                    tracing::warn!(error = %e, "skipping unusable CFEE activity");
                }
            }
        }

        if rows.len() < ACTIVITY_PAGE_SIZE {
            return stats;
        }
        page_token = last_id;
        if page_token.is_none() {
            tracing::warn!("adjustment ingest: no page token available; stopping early");
            return stats;
        }
    }
    tracing::warn!(
        cap = ACTIVITY_PAGE_CAP,
        "adjustment ingest hit the page cap"
    );
    stats
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct DivergenceStats {
    pub compared: u64,
    pub diverged: u64,
    pub errors: u64,
}

/// Ledger-vs-broker comparison over the UNION of both sides.
///
/// Pure, so the interesting case — an instrument the broker holds that our
/// ledger has never heard of — is testable without a broker.
///
/// **No tolerance.** CFEE rows explain fee dust exactly, so anything still
/// diverging is a real disagreement; a threshold here would give one somewhere
/// to hide, which is precisely what B5-BL9 was about.
pub fn divergences(
    ledger: &[(String, Decimal)],
    broker: &[(String, Decimal)],
) -> Vec<(String, Decimal, Decimal)> {
    let mut ids: BTreeSet<&str> = BTreeSet::new();
    ids.extend(ledger.iter().map(|(i, _)| i.as_str()));
    ids.extend(broker.iter().map(|(i, _)| i.as_str()));
    ids.into_iter()
        .filter_map(|id| {
            let pick = |v: &[(String, Decimal)]| {
                v.iter()
                    .find(|(i, _)| i == id)
                    .map(|(_, q)| *q)
                    .unwrap_or(Decimal::ZERO)
            };
            let (l, b) = (pick(ledger), pick(broker));
            (l != b).then(|| (id.to_string(), l, b))
        })
        .collect()
}

/// Compare the corrected ledger against broker truth and log any residual.
///
/// Reports only — never auto-corrects. Correcting an UNEXPLAINED divergence
/// would mean inventing a fill, which is the one thing this design must not do.
pub async fn report_divergence(deps: &ReconcileDeps) -> DivergenceStats {
    let mut stats = DivergenceStats::default();

    let ledger = match sdb::net_positions(&deps.pool).await {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(error = %e, "divergence check: ledger read failed");
            stats.errors += 1;
            return stats;
        }
    };
    let raw = match deps.client.list_positions().await {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(error = %e, "divergence check: broker read failed");
            stats.errors += 1;
            return stats;
        }
    };

    let mut broker: Vec<(String, Decimal)> = Vec::new();
    for p in &raw {
        let Some(id) = deps
            .registry
            .resolve_broker("alpaca", &p.symbol, p.asset_class.as_deref())
        else {
            tracing::warn!(symbol = %p.symbol, "divergence check: unresolvable broker symbol");
            stats.errors += 1;
            continue;
        };
        match Decimal::from_str(&p.qty) {
            Ok(q) => broker.push((id.to_string(), q)),
            Err(e) => {
                tracing::warn!(error = %e, symbol = %p.symbol, "divergence check: unparsable qty");
                stats.errors += 1;
            }
        }
    }

    let found = divergences(&ledger, &broker);
    stats.compared = ledger.len().max(broker.len()) as u64;
    stats.diverged = found.len() as u64;
    for (id, l, b) in found {
        metrics::counter!("ledger_broker_divergence_total").increment(1);
        tracing::warn!(
            instrument_id = %id, ledger = %l, broker = %b,
            "ledger disagrees with broker truth after fee correction"
        );
    }
    stats
}

/// Keep (emit) an order only if its `updated_at` is strictly newer than the
/// in-memory high-water mark seen this process lifetime. A fresh process starts
/// at 0 and re-emits the full lookback; B dedups either way — this only trims
/// redundant bus traffic within a run.
pub fn keep_update(update_ns: i64, watermark: i64) -> bool {
    update_ns > watermark
}

/// The high-water mark after a pass: everything seen, except that it never
/// passes an update whose produce failed, so the next pass sends it again
/// (B dedups what was already delivered). Without this a failed produce is
/// lost for the rest of the process's life.
pub fn next_watermark(max_seen: i64, first_failed_ns: Option<i64>) -> i64 {
    match first_failed_ns {
        Some(f) => max_seen.min(f - 1),
        None => max_seen,
    }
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
    // `>=`, not `==`: a vendor that ever answered MORE than asked would be
    // just as incomplete as one that answered exactly the cap.
    let page_complete = (orders.len() as u32) < LIMIT;
    if !page_complete {
        metrics::counter!("reconcile_page_truncated_total").increment(1);
        tracing::warn!(
            limit = LIMIT,
            "reconcile fetch hit the page limit; pending rows absent from it are confirmed by key"
        );
    }

    let mut stats = SweepStats {
        page_truncated: !page_complete,
        ..SweepStats::default()
    };
    let mut broker_ids: HashMap<String, String> = HashMap::new();
    let mut max_seen = *watermark;
    let mut first_failed: Option<i64> = None;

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
                stats.produce_errors += 1;
                first_failed =
                    Some(first_failed.map_or(update.ts_event_ns, |f| f.min(update.ts_event_ns)));
                metrics::counter!("reconcile_produce_errors_total").increment(1);
                tracing::warn!(error = %err, "reconcile produce failed");
            }
        }
    }
    *watermark = next_watermark(max_seen, first_failed);

    // Stale-pending sweep against the same fetched truth.
    let present: HashSet<String> = broker_ids.keys().cloned().collect();
    match sdb::pending_submissions(&deps.pool).await {
        Ok(rows) => {
            for row in rows {
                let resolution = resolve_pending(
                    &row.client_order_id,
                    row.ts_submitted,
                    &present,
                    page_complete,
                    deps.pending_grace_ns,
                    now_ns,
                );
                // A full page proves presence, never absence: the order may
                // sit past the cut. Ask the broker for this key alone, and
                // let THAT answer decide. Paced like every broker call; a
                // stale pending row is rare, so this costs a slot only when
                // the page was full AND a row is in doubt.
                let (resolution, by_key_id) = match resolution {
                    PendingResolution::Unconfirmed => {
                        match deps
                            .client
                            .order_by_client_order_id(&row.client_order_id)
                            .await
                        {
                            Ok(Some(found)) => {
                                stats.pending_confirmed_by_key += 1;
                                metrics::counter!("reconcile_pending_confirmed_by_key", "outcome" => "present")
                                    .increment(1);
                                (PendingResolution::Submitted, Some(found.id))
                            }
                            Ok(None) => {
                                stats.pending_confirmed_by_key += 1;
                                metrics::counter!("reconcile_pending_confirmed_by_key", "outcome" => "absent")
                                    .increment(1);
                                (PendingResolution::Failed, None)
                            }
                            Err(err) => {
                                stats.pending_unconfirmed += 1;
                                metrics::counter!("reconcile_pending_unconfirmed_total")
                                    .increment(1);
                                tracing::warn!(
                                    error = %err,
                                    client_order_id = %row.client_order_id,
                                    "reconcile: page was full and the per-key read failed; row left pending"
                                );
                                (PendingResolution::Leave, None)
                            }
                        }
                    }
                    other => (other, None),
                };
                match resolution {
                    PendingResolution::Unconfirmed => unreachable!("resolved by key above"),
                    PendingResolution::Submitted => {
                        let broker_id = by_key_id
                            .or_else(|| broker_ids.get(&row.client_order_id).cloned())
                            .unwrap_or_default();
                        if let Err(err) =
                            sdb::mark_submitted(&deps.pool, &row.client_order_id, &broker_id, 200)
                                .await
                        {
                            stats.pending_write_errors += 1;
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
                            stats.pending_write_errors += 1;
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
        Err(err) => {
            stats.pending_read_failed = true;
            tracing::error!(error = %err, "reconcile pending_submissions query failed");
        }
    }

    metrics::counter!("reconcile_sweeps_total").increment(1);
    metrics::counter!("reconcile_orders_seen").increment(stats.orders_seen);
    Ok(stats)
}

/// Periodic reconcile loop: sweep, then sleep. A failed sweep is logged and
/// retried next interval — the loop never dies. Runs one sweep immediately on
/// start (catches gaps accrued while the process was down).
/// Everything one loop iteration did. Every pass reports, so a pass that stops
/// running becomes observable instead of silent.
#[derive(Debug, Default)]
pub struct TickStats {
    /// `None` when the reconcile fetch itself failed (the per-order problems
    /// are counted inside `SweepStats`, not here).
    pub reconcile: Option<SweepStats>,
    pub protect: crate::submit::protect::ProtectStats,
    pub extended_expiry: crate::submit::extended_expiry::ExpiryStats,
    pub adjustments: AdjustmentStats,
    pub splits: SplitStats,
    pub funding: FundingStats,
    pub divergence: DivergenceStats,
}

/// One iteration of the reconcile loop: reconcile orders, re-arm protection,
/// ingest fee adjustments, report divergence.
///
/// Split out of [`run`] so the WIRING is testable. `run` is an infinite loop and
/// therefore untestable by construction, which meant nothing stopped an edit
/// from quietly dropping a pass — and "the call site was never wired" is this
/// repo's most expensive recurring defect (`PGPASSWORD` reaching no service, the
/// silenced protective sweep). Each pass's stats come back so a test can assert
/// it actually ran.
pub async fn tick(
    deps: &ReconcileDeps,
    protect: &crate::submit::protect::ProtectDeps,
    watermark: &mut i64,
) -> TickStats {
    let mut out = TickStats::default();

    match reconcile_once(deps, watermark).await {
        Ok(stats) => {
            tracing::info!(?stats, "reconcile sweep complete");
            out.reconcile = Some(stats);
        }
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
    out.protect = crate::submit::protect::sweep_unprotected(protect).await;
    if out.protect.wanted > 0 {
        tracing::info!(stats = ?out.protect, "unprotected-position sweep examined candidates");
    }

    // R2. Unconditional, and deliberately NOT folded into the sweep above: that
    // one walks positions, and the order this bounds is one that never filled,
    // so it has no position to be found through. An extended-hours order's
    // time-in-force cannot express "this session only", so the deadline is
    // ours to enforce -- and only here, where the whole live book is visible.
    out.extended_expiry = crate::submit::extended_expiry::expire_extended_orders(protect).await;
    if out.extended_expiry.expired > 0 {
        tracing::info!(stats = ?out.extended_expiry, "extended-hours orders past their lifetime");
    }

    // B5-BL9. Unconditional, for the same reason the protective sweep above
    // is: this repairs the LEDGER's arithmetic, and net_position feeds order
    // sizing, the panic sweep and the risk gate. Skipping it because an
    // unrelated broker fetch failed would leave that number wrong at exactly
    // the moment it is being relied on.
    out.adjustments = ingest_adjustments(deps).await;
    // F-43. Before the divergence check like the fee walk, so a split posted
    // since the last pass is in the ledger the check reads.
    out.splits = ingest_splits(deps).await;
    out.funding = ingest_funding(deps).await;
    if out.adjustments.seen > 0 {
        tracing::info!(adj = ?out.adjustments, "adjustment ingest complete");
    }
    // Only when something was written: like funding, this re-reads every
    // split since inception each pass.
    if out.splits.inserted > 0 || out.splits.errors > 0 {
        tracing::info!(splits = ?out.splits, "split ingest wrote rows");
    }
    // Logged only when something was actually WRITTEN. Unlike the adjustment
    // walk this re-reads the same rows every sweep by design, so `seen > 0` is
    // the steady state and would be pure noise once a minute, forever.
    if out.funding.inserted > 0 || out.funding.errors > 0 {
        tracing::info!(funding = ?out.funding, "funding ingest wrote rows");
    }

    // Immediately after the ingest, so this reads a ledger that already
    // carries this pass's corrections. Anything still diverging is a real
    // disagreement rather than fee dust we simply had not recorded yet.
    out.divergence = report_divergence(deps).await;
    if out.divergence.diverged > 0 || out.divergence.errors > 0 {
        tracing::warn!(div = ?out.divergence, "ledger/broker divergence check");
    }

    out
}

/// One [`tick`], recorded on `beat` for `GET /system/order-path` (gap #45).
/// The pass itself is unchanged; only what it did is kept.
pub async fn pass(
    deps: &ReconcileDeps,
    protect: &crate::submit::protect::ProtectDeps,
    watermark: &mut i64,
    beat: &super::beat::ReconcileBeat,
) -> TickStats {
    let stats = tick(deps, protect, watermark).await;
    beat.record(common::time::now_unix_ns(), &stats);
    stats
}

pub async fn run(
    deps: ReconcileDeps,
    interval: Duration,
    beat: std::sync::Arc<super::beat::ReconcileBeat>,
) {
    crate::submit::protect::describe_metrics();
    // The R-BL9 backstop shares this loop's interval and its broker client.
    let protect = crate::submit::protect::ProtectDeps {
        pool: deps.pool.clone(),
        client: deps.client.clone(),
        registry: deps.registry.clone(),
        quote_cache: deps.quote_cache.clone(),
    };
    let mut watermark: i64 = 0;
    loop {
        // Unlike the OMS consume loop, this one DOES stop: a sweep is periodic
        // catch-up work with no deadline, so the right move on shutdown is not
        // to start another. Whatever the next start finds, this one would have
        // found too — that is what makes a sweep a sweep.
        if common::shutdown::is_stopping() {
            tracing::info!("reconcile sweep stopping; no further passes");
            return;
        }
        {
            // A pass can submit (`pending_submitted`) and re-arm protection.
            // The guard covers the whole pass rather than each submit, because
            // a half-applied sweep is the state it exists to resolve.
            let _critical = common::shutdown::critical().await;
            pass(&deps, &protect, &mut watermark, &beat).await;
        }
        tokio::time::sleep(interval).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_produce_holds_the_watermark_below_it() {
        assert_eq!(next_watermark(50, None), 50);
        // Sent 10, failed 20, sent 50: the next pass resends from 20.
        assert_eq!(next_watermark(50, Some(20)), 19);
        assert!(keep_update(20, next_watermark(50, Some(20))));
        assert!(!keep_update(10, next_watermark(50, Some(20))));
    }

    #[test]
    fn keeps_updates_newer_than_watermark_only() {
        assert!(keep_update(100, 50));
        assert!(!keep_update(50, 50)); // equal → already seen
        assert!(!keep_update(10, 50));
    }

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    #[test]
    fn an_agreeing_book_reports_nothing() {
        let l = vec![("BTC-USD.X".to_string(), d("0.5"))];
        let b = vec![("BTC-USD.X".to_string(), d("0.5"))];
        assert!(divergences(&l, &b).is_empty());
    }

    /// The case `admin/panic.rs` documents as a gap live verification found
    /// once: the broker holds something our ledger never heard of. Only a UNION
    /// over both sides surfaces it — iterating the ledger alone cannot.
    #[test]
    fn a_broker_position_absent_from_the_ledger_is_reported() {
        let b = vec![("BTC-USD.X".to_string(), d("0.5"))];
        assert_eq!(
            divergences(&[], &b),
            vec![("BTC-USD.X".to_string(), Decimal::ZERO, d("0.5"))]
        );
    }

    #[test]
    fn a_ledger_position_absent_from_the_broker_is_reported() {
        let l = vec![("BTC-USD.X".to_string(), d("0.5"))];
        assert_eq!(
            divergences(&l, &[]),
            vec![("BTC-USD.X".to_string(), d("0.5"), Decimal::ZERO)]
        );
    }

    /// No tolerance gate: after CFEE correction there is no such thing as
    /// expected dust, so even a one-satoshi residual is reported.
    #[test]
    fn a_tiny_residual_is_still_reported() {
        let l = vec![("BTC-USD.X".to_string(), d("0.50000001"))];
        let b = vec![("BTC-USD.X".to_string(), d("0.5"))];
        assert_eq!(divergences(&l, &b).len(), 1);
    }

    fn walked(seen: u64, errors: u64) -> FundingStats {
        FundingStats {
            seen,
            errors,
            ..FundingStats::default()
        }
    }

    /// The failure this exists for, measured on 2026-09-10: a walk that reads
    /// `[]` is silent in the log -- exactly like the healthy steady state -- so
    /// a fetch that stopped returning journals would go unnoticed forever.
    #[test]
    fn a_walk_seeing_fewer_journals_than_recorded_is_a_shortfall() {
        assert_eq!(funding_shortfall(&walked(0, 0), 1), 1);
        assert_eq!(funding_shortfall(&walked(1, 0), 3), 2);
    }

    /// The healthy steady state on this account: one journal, re-read every
    /// sweep. Must stay silent, or the check is noise once a minute forever.
    #[test]
    fn a_walk_that_sees_everything_recorded_is_not_a_shortfall() {
        assert_eq!(funding_shortfall(&walked(1, 0), 1), 0);
        // A fresh account: nothing at the broker, nothing recorded.
        assert_eq!(funding_shortfall(&walked(0, 0), 0), 0);
        // More seen than recorded: new journals or unusable rows, never a gap.
        assert_eq!(funding_shortfall(&walked(2, 0), 1), 0);
    }

    /// A failed fetch already logs an error and bumps its own counter. The walk
    /// stopped early, so a low `seen` there is expected rather than a
    /// contradiction, and reporting it twice would make one fault look like
    /// two.
    #[test]
    fn a_walk_that_errored_is_not_also_a_shortfall() {
        assert_eq!(funding_shortfall(&walked(0, 1), 1), 0);
    }

    /// Output order is deterministic regardless of input order, so a log line
    /// is reproducible across runs.
    #[test]
    fn divergences_are_reported_in_a_deterministic_order() {
        let l = vec![
            ("ETH-USD.X".to_string(), d("1")),
            ("BTC-USD.X".to_string(), d("1")),
        ];
        let ids: Vec<String> = divergences(&l, &[])
            .into_iter()
            .map(|(i, _, _)| i)
            .collect();
        assert_eq!(ids, vec!["BTC-USD.X".to_string(), "ETH-USD.X".to_string()]);
    }
}
