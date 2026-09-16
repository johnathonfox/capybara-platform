//! The post-fill protective stop (R-BL9): planning ([`plan`]), the durable
//! record ([`db`]), and the placement routine that turns one into the other.
//!
//! # Why this exists
//!
//! Principle #6 says every bot position is guarded by broker-held protection,
//! never an in-memory "mental stop". For equities that is an attached bracket,
//! placed atomically with the entry — so this module does not place one. It is
//! still involved, because a bracket can be CANCELLED (`close_position` cancels
//! the legs whenever the balance is reserved, which for an equity is always),
//! and a close that then fails leaves the position live and unguarded. Until
//! `F-7` the sweep could not see that position at all; it now asks the broker
//! what it holds rather than asking our own metadata what we intended. For crypto Alpaca refuses a bracket
//! outright and refuses a plain `stop`, so the only broker-held stop available
//! is a standalone `stop_limit` placed *after* the position exists — measured
//! against paper on 2026-08-04, see
//! `docs/verification/2026-08-04-r-bl8-bot-emitted-order.md`.
//!
//! That splits "protected" into two moments, and the gap between them is the
//! risk this module manages.
//!
//! # Two callers, one implementation
//!
//! * The **fill trigger** (`oms::consume`) runs the instant an entry reaches a
//!   terminal status. This is what makes protection prompt.
//! * The **sweep** (`reconcile::sweep`) re-enumerates every entry that wanted a
//!   stop and never got one. This is what makes protection eventual — covering
//!   a crash between fill and placement, a broker error, a rejected order, and
//!   a fill whose Kafka offset was already committed.
//!
//! Both funnel into the same `protect_one`, so there is exactly one answer to
//! "what protects a filled entry" — the same reason `spec-engine` is one
//! interpreter (principle #8).
//!
//! # Place first, record second
//!
//! The order of those two steps is the load-bearing decision. Recording a claim
//! *before* the broker call would mark the position protected while nothing
//! actually rests at the broker — silently unprotected, and invisible to the
//! very sweep that exists to find that.
//!
//! The cost is the opposite window: a crash after placing but before recording
//! leaves an order at the broker our ledger does not know about. That one is
//! recoverable and self-correcting — the retry reuses the same derived
//! `client_order_id`, Alpaca rejects it as a duplicate, and the error path
//! resolves the existing order by that key rather than trusting the error text.
//! An unrecorded-but-real stop converges; a recorded-but-absent stop does not.
//!
//! That recovery has two teeth, both added after it bit us live on 2026-08-04.
//! The lookup only accepts an order that is still **live**, because Alpaca
//! keeps a `client_order_id` reserved after cancellation and would otherwise
//! hand back a dead order to be recorded as protection. And the key carries an
//! **attempt** number, because a key derived once is single-use — so a position
//! re-armed after a cancel could otherwise never actually be re-protected.

pub mod db;
pub mod plan;

use std::sync::Arc;

use contracts::proto::orders::Status;
use contracts::registry::Registry;
use sqlx::PgPool;
use tracing::{info, warn};

use crate::submit::alpaca::TradingClient;
use crate::submit::db::ProtectionShape;

pub use plan::{
    plan, protective_client_order_id, should_protect, side_str, slip_bps_from_env, to_alpaca_body,
    ProtectiveStop, DEFAULT_SLIP_BPS,
};

/// Everything placing a protective stop needs: the ledger that records intent,
/// the one broker client, and the registry that maps an instrument id to a
/// venue symbol.
#[derive(Clone)]
pub struct ProtectDeps {
    pub pool: PgPool,
    pub client: Arc<TradingClient>,
    pub registry: Arc<Registry>,
}

/// What happened for one entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Protected {
    /// A protective order rests at the broker and its id is now recorded.
    Placed(String),
    /// A concurrent attempt recorded it first. Still protected — both racers
    /// derive the same broker key, so they describe the same resting order.
    AlreadyPlaced,
    /// Nothing to do: no stop requested, one already recorded, or the entry is
    /// not settled enough to size a stop against.
    NotSettled,
    /// Wanted, and NOT placed. The row stays flagged so the next sweep retries.
    Failed(String),
    /// The broker already holds protection for this position — an attached
    /// bracket leg, or a stop from an earlier attempt we never recorded. The
    /// steady state for an equity, and NOT a problem.
    BrokerHolds,
    /// The broker holds no position, so the obligation is discharged and the
    /// row will never be examined again (`F-7`).
    Retired,
}

/// One sweep pass. `wanted` counts rows examined, not problems.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ProtectStats {
    pub wanted: u64,
    pub placed: u64,
    pub not_settled: u64,
    pub failed: u64,
    /// Positions the BROKER already guards. Expected to be the bulk of a
    /// healthy sweep once equities are visible at all.
    pub broker_holds: u64,
    /// Rows discharged this pass because the position is gone.
    pub retired: u64,
}

pub fn describe_metrics() {
    metrics::describe_counter!(
        "protective_stops_placed_total",
        "broker-held protective stops placed for filled bot entries"
    );
    metrics::describe_counter!(
        "protective_stop_failures_total",
        "filled entries left UNPROTECTED because their stop could not be placed"
    );
    metrics::describe_counter!(
        "protective_stop_recovered_total",
        "protective orders found already resting at the broker but unrecorded (crash recovery)"
    );
    metrics::describe_counter!(
        "protective_stops_retired_total",
        "protection obligations discharged because the broker holds no position"
    );
    metrics::describe_gauge!(
        "protective_stops_pending",
        "filled entries still wanting a protective stop after a sweep pass"
    );
    metrics::describe_counter!(
        "protective_stop_dead_cleared_total",
        "recorded protective orders found no longer live at the broker and re-armed"
    );
    metrics::describe_counter!(
        "protective_stop_sweep_truncated_total",
        "sweeps that hit the page limit, leaving some entries unattempted"
    );
}

/// Place the protective stop for one entry, if it needs one.
///
/// The fill trigger's entry point: the caller names an order, and this re-reads
/// the ledger and applies its own settled-ness check — so no caller has to
/// decide for itself whether a given lifecycle event warrants protection.
pub async fn ensure_protected(deps: &ProtectDeps, client_order_id: &str) -> Protected {
    match db::wanted(&deps.pool, client_order_id).await {
        Ok(Some(w)) => protect_one(deps, &w, Trigger::Fill).await,
        Ok(None) => Protected::NotSettled,
        Err(err) => {
            // A read failure is not evidence the entry is fine, so it is a
            // failure rather than a quiet "nothing to do" -- the sweep retries.
            warn!(client_order_id, error = %err, "protective-stop lookup failed");
            metrics::counter!("protective_stop_failures_total").increment(1);
            Protected::Failed(err.to_string())
        }
    }
}

/// The backstop: attempt every entry that wants a stop and has none.
///
/// Never returns `Err` — a sweep that dies on one bad row stops protecting
/// every other one.
pub async fn sweep_unprotected(deps: &ProtectDeps) -> ProtectStats {
    let rows = match db::all_wanted(&deps.pool).await {
        Ok(rows) => rows,
        Err(err) => {
            warn!(error = %err, "unprotected-position sweep query failed");
            metrics::counter!("protective_stop_failures_total").increment(1);
            return ProtectStats::default();
        }
    };
    if rows.len() as i64 >= db::SWEEP_LIMIT {
        // Never a silent cap: a truncated pass means some filled entry was not
        // even looked at this round.
        warn!(
            limit = db::SWEEP_LIMIT,
            "unprotected-position sweep hit its page limit; some entries went unattempted"
        );
        metrics::counter!("protective_stop_sweep_truncated_total").increment(1);
    }

    let keys: Vec<(&str, i16, bool)> = rows
        .iter()
        .map(|w| {
            let status = Status::try_from(w.status).unwrap_or(Status::Unspecified);
            (
                w.instrument_id.as_str(),
                w.side,
                plan::should_protect(status, w.filled_qty),
            )
        })
        .collect();
    let superseded = plan::superseded(&keys);

    let mut stats = ProtectStats::default();
    for (w, superseded) in rows.iter().zip(superseded) {
        stats.wanted += 1;
        match protect_one(deps, w, Trigger::Sweep { superseded }).await {
            Protected::Placed(_) | Protected::AlreadyPlaced => stats.placed += 1,
            Protected::NotSettled => stats.not_settled += 1,
            Protected::Failed(_) => stats.failed += 1,
            Protected::BrokerHolds => stats.broker_holds += 1,
            Protected::Retired => stats.retired += 1,
        }
    }
    // Positions still relying on the NEXT pass. This is the number worth
    // alerting on: a non-zero steady state means something is holding an
    // unprotected position.
    metrics::gauge!("protective_stops_pending").set(stats.failed as f64);
    stats
}

/// Which caller is asking. The two differ in ONE respect, and it matters:
/// at fill time an attached bracket is already guarding the position, so the
/// fill trigger must not place a second stop on top of it. By sweep time the
/// question is no longer what we intended but what the broker actually holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trigger {
    Fill,
    /// `superseded`: a newer row wants protection for the same instrument and
    /// side, so this one may retire or report guarded but must not arm.
    Sweep {
        superseded: bool,
    },
}

/// Discharge a row's protection obligation permanently.
///
/// Only ever called where the broker POSITIVELY reported no position — never on
/// a lookup error, and never on the zero that a 404 or a full reservation would
/// produce. Loud, because a retirement is irreversible from the sweep's side.
async fn retire(
    deps: &ProtectDeps,
    w: &db::Wanted,
    position_symbol: &str,
    reason: &str,
) -> Protected {
    match db::retire(&deps.pool, &w.client_order_id).await {
        Ok(_) => {
            info!(
                client_order_id = %w.client_order_id,
                instrument_id = %w.instrument_id,
                position_symbol = %position_symbol,
                reason,
                "protection obligation retired: the position no longer exists"
            );
            metrics::counter!("protective_stops_retired_total").increment(1);
            Protected::Retired
        }
        // The position is gone either way, so nothing is exposed -- but the row
        // will be re-examined next pass, so this must not read as success.
        Err(err) => fail(w, format!("retire failed: {err}")),
    }
}

/// Cancel an extended-hours exit that is holding a position's entire balance
/// while nothing guards it.
///
/// **The deadlock.** `close_position` cancels a bracket whenever the balance is
/// reserved — which for an equity is always — and then, out of hours, submits a
/// LIMIT rather than a market order, because the broker refuses `market` with
/// `extended_hours`. If that limit does not fill (a thin book is the premise of
/// the whole feature) the position has no stop AND no available quantity, so
/// the sweep logs "nothing available to protect" on every pass while the
/// position sits unguarded. In regular hours the equivalent window is the
/// milliseconds a market close takes; out here it is the rest of the session,
/// and for a PRE-MARKET exit it runs into the regular open.
///
/// Cancelling is safe because it is not a decision to stay in the position: the
/// strategy re-evaluates on its next bar and re-issues the exit if it still
/// wants out. What it buys is that protection can come back in the meantime.
///
/// Failure is logged and dropped deliberately. This runs inside a sweep pass
/// that is about to report `NotSettled` anyway; a failed cancel changes nothing
/// about that, and the next pass retries. It must never abort the sweep, which
/// has other positions to check.
async fn reclaim_stale_extended_exit(
    deps: &ProtectDeps,
    live_orders: &[Box<serde_json::value::RawValue>],
    w: &db::Wanted,
) {
    let Some(order_id) = plan::stale_extended_exit(
        live_orders,
        side_str(w.side),
        common::time::now_unix_ns(),
        plan::extended_exit_max_age_ns(),
    ) else {
        return;
    };
    match deps.client.cancel_order_by_id(&order_id).await {
        Ok(()) => {
            info!(
                client_order_id = %w.client_order_id,
                canceled_order_id = %order_id,
                "reclaimed the balance from a stale extended-hours exit; protection can re-arm"
            );
            metrics::counter!("extended_exit_reclaimed_total").increment(1);
        }
        Err(err) => {
            tracing::warn!(
                client_order_id = %w.client_order_id,
                order_id = %order_id,
                error = %err,
                "could not cancel a stale extended-hours exit; position stays unprotected"
            );
            metrics::counter!("extended_exit_reclaim_errors_total").increment(1);
        }
    }
}

/// How long the fill trigger waits for a close or sweep placement on the same
/// instrument before handing the position to the sweep.
const DEFAULT_FILL_PROTECTION_LOCK_WAIT_MS: u64 = 5_000;

async fn protect_one(deps: &ProtectDeps, w: &db::Wanted, trigger: Trigger) -> Protected {
    let status = Status::try_from(w.status).unwrap_or(Status::Unspecified);
    if !plan::should_protect(status, w.filled_qty) {
        return Protected::NotSettled;
    }

    // An ATTACHED bracket is already resting the instant the entry fills, so
    // the fill trigger has nothing to do — placing here would put a second stop
    // on top of the bracket's own leg and sell the position twice on the way
    // down. Only the sweep re-examines an attached row, and only because the
    // broker can stop holding those legs (`close_position` cancels them).
    if trigger == Trigger::Fill && w.shape == ProtectionShape::Attached {
        return Protected::NotSettled;
    }

    // Past this line the position is live and unprotected, so every remaining
    // exit is a loud `Failed` that keeps the row flagged -- never a quiet
    // "nothing to do", which would retire the sweep's only record of it.
    let Some(instrument) = deps.registry.get(&w.instrument_id) else {
        return fail(w, "instrument is not in the registry".to_string());
    };
    let Some(venue) = instrument.venues.get("alpaca").cloned() else {
        return fail(w, "instrument has no alpaca venue".to_string());
    };
    // Carried to `to_alpaca_body`: a crypto re-arm must be a `stop_limit`
    // (Alpaca refuses a plain `stop` there) while an equity re-arm must NOT be.
    let asset_class = instrument.asset_class;
    // TWO different symbols, and they differ for every crypto instrument.
    // Orders take the slashed `BTC/USD`; the positions endpoint answers to the
    // slashless `BTCUSD` (LESSONS). Using the order symbol for the position
    // read 404s, and `position_qty_available` maps a 404 to zero -- so it reads
    // as "no position to protect" and the sweep goes quiet on a live position.
    // Observed exactly that way on 2026-08-04.
    let symbol = venue.symbol.clone();
    let position_symbol = crate::submit::http::position_lookup_symbol(&venue);

    // #79. Held from the broker reads through the placement and its record, and
    // taken by `close_position` and the panic path across their cancel and
    // close. Without it a reader could lose the race to a close that fills and
    // then rest a stop on a flat account.
    //
    // The sweep never waits: a holder is mid-broker-call and the next pass
    // sees its outcome. The fill trigger waits briefly, because it runs once
    // and skipping would leave a fresh position unguarded until the next sweep.
    let lock = match trigger {
        Trigger::Fill => {
            db::lock_instrument(
                &deps.pool,
                &w.instrument_id,
                std::time::Duration::from_millis(common::config::env_parse(
                    "FILL_PROTECTION_LOCK_WAIT_MS",
                    DEFAULT_FILL_PROTECTION_LOCK_WAIT_MS,
                )),
            )
            .await
        }
        Trigger::Sweep { .. } => db::try_lock_instrument(&deps.pool, &w.instrument_id).await,
    };
    let _instrument_lock = match lock {
        Ok(Some(lock)) => lock,
        Ok(None) if trigger == Trigger::Fill => {
            return fail(
                w,
                "instrument lock busy past the fill-trigger wait; the sweep will retry".to_string(),
            )
        }
        Ok(None) => {
            info!(
                client_order_id = %w.client_order_id,
                instrument_id = %w.instrument_id,
                "instrument busy (a close or another placement holds it); retrying next pass"
            );
            return Protected::NotSettled;
        }
        Err(err) => return fail(w, format!("instrument lock failed: {err}")),
    };
    // Bumped when a dead recorded order is cleared below, so the new placement
    // gets a key Alpaca has not already reserved.
    let mut attempt = w.attempt;

    // Size against BROKER truth, not our ledger. Alpaca fee-shaves a crypto
    // buy, so a stop for the full filled quantity is rejected outright and the
    // position stays unprotected -- measured live on 2026-08-04, and the same
    // rule LESSONS already carries for the close path.
    let available = match trigger {
        // Unchanged from the crypto path this module was built for: size
        // against broker truth and place. Reached only for `PostFill`.
        Trigger::Fill => match deps.client.position_qty_available(&position_symbol).await {
            Ok(q) => q,
            Err(err) => return fail(w, format!("position lookup failed: {err}")),
        },
        // `F-7`. Ask the BROKER what it holds, rather than asking our own
        // submission metadata what we once intended. That one substitution
        // closes both halves: an equity that lost its bracket legs becomes
        // visible, and a position that has closed becomes retirable.
        Trigger::Sweep { superseded } => {
            // ORDERS FIRST, then the position (#79). A close that fills between
            // the two reads then shows as no position (retire); one still
            // resting has already reserved the quantity, so `qty_available` is
            // 0 and nothing is placed. Reading the position first left a window
            // where the close filled after it and the stop landed on a flat
            // account.
            //
            // The slashed, submission-time symbol -- the same one a cancel is
            // issued against (`cancel_scope::cancel_scope_symbol`).
            //
            // `list_LIVE_orders_for_symbol`, NOT the `status=open` variant: a
            // bracket's stop leg is `held` while its take-profit is `new`, and
            // Alpaca's `open` filter drops `held`. Reading protection off that
            // set called a guarded position unprotected (measured live
            // 2026-08-21).
            let open_orders = match deps.client.list_live_orders_for_symbol(&symbol).await {
                Ok(o) => o,
                Err(err) => return fail(w, format!("open-order lookup failed: {err}")),
            };
            // NOT `position_qty_available`, which folds a 404 into zero and so
            // cannot tell a closed position from an equity whose bracket has
            // reserved every unit. Retiring on that confusion would delete the
            // sweep's only record of a live position.
            let snapshot = match deps.client.position_snapshot(&position_symbol).await {
                Ok(s) => s,
                Err(err) => return fail(w, format!("position lookup failed: {err}")),
            };
            let Some(position) = snapshot else {
                return retire(deps, w, &position_symbol, "broker holds no position").await;
            };
            // Where this row's recorded protective order stands. Not being in
            // the symbol's newest-orders page is not evidence it is dead -- an
            // old live GTC stop can fall out of it -- so ask for it by id.
            let recorded = match w.protective_order_id.as_deref() {
                None => None,
                Some(id) => match plan::recorded_stop_in(&open_orders, id) {
                    Some(state) => Some((id, state)),
                    None => match deps.client.order_status_by_id(id).await {
                        Ok(found) => Some((
                            id,
                            plan::recorded_stop_from_status(
                                found.as_ref().and_then(|o| o.status.as_deref()),
                                found.as_ref().and_then(|o| o.filled_qty.as_deref()),
                            ),
                        )),
                        Err(err) => {
                            return fail(
                                w,
                                format!("recorded protective order lookup failed: {err}"),
                            )
                        }
                    },
                },
            };
            match plan::sweep_verdict(
                &open_orders,
                position.qty,
                plan::side_str(w.side),
                recorded,
                w.filled_qty,
                plan::coverage_tolerance_pct_from_env(),
            ) {
                plan::SweepVerdict::BrokerHolds => return Protected::BrokerHolds,
                plan::SweepVerdict::Retire(reason) => {
                    return retire(deps, w, &position_symbol, reason).await
                }
                plan::SweepVerdict::Arm { .. } if superseded => {
                    info!(
                        client_order_id = %w.client_order_id,
                        instrument_id = %w.instrument_id,
                        "not arming: a newer filled entry on this instrument carries the current stop"
                    );
                    return Protected::NotSettled;
                }
                plan::SweepVerdict::Arm { clear_dead } => {
                    if let Some(dead) = clear_dead {
                        match db::clear_dead_protection(&deps.pool, &w.client_order_id, &dead).await
                        {
                            Ok(Some(new_attempt)) => {
                                warn!(
                                    client_order_id = %w.client_order_id,
                                    instrument_id = %w.instrument_id,
                                    dead_protective_order_id = %dead,
                                    "recorded protective order is no longer live at the broker; re-arming"
                                );
                                metrics::counter!("protective_stop_dead_cleared_total")
                                    .increment(1);
                                attempt = new_attempt;
                            }
                            // Someone else cleared or replaced it first; the
                            // next pass sees their result.
                            Ok(None) => return Protected::NotSettled,
                            Err(err) => {
                                return fail(
                                    w,
                                    format!("clearing a dead protective order failed: {err}"),
                                )
                            }
                        }
                    }
                    // A resting extended-hours EXIT reserves the whole
                    // position, so `qty_available` reads 0 and this sweep --
                    // and every sweep after it -- cannot re-arm. Reclaim the
                    // balance so the next pass can.
                    if position.qty_available.is_zero() {
                        reclaim_stale_extended_exit(deps, &open_orders, w).await;
                    }
                    position.qty_available
                }
            }
        }
    };
    let qty = plan::protective_qty(w.filled_qty, available);
    if qty.is_zero() {
        // The broker holds nothing to protect: the position closed between the
        // fill and now. Not a failure -- there is no exposure to guard. The row
        // stays flagged and the next sweep re-checks, which is cheap and
        // self-resolving if this was a momentary view of a settling position.
        //
        // LOGGED, not silent. A zero here is also what a wrong `position_symbol`
        // produces (a 404 maps to zero), and when that happened on 2026-08-04
        // the sweep went completely quiet over a live unprotected position --
        // indistinguishable from having no work to do. One line makes the two
        // cases tell apart.
        info!(
            client_order_id = %w.client_order_id,
            position_symbol = %position_symbol,
            filled_qty = %w.filled_qty,
            "no protective stop placed: broker reports nothing available to protect"
        );
        metrics::counter!("protective_stop_nothing_to_protect_total").increment(1);
        return Protected::NotSettled;
    }

    let Some(stop) = plan::plan(
        plan::side_str(w.side),
        qty,
        w.stop_px,
        plan::slip_bps_from_env(),
    ) else {
        return fail(w, "no plannable stop (unrecognized entry side)".to_string());
    };

    let key = plan::protective_client_order_id(&w.client_order_id, attempt);
    let body = plan::to_alpaca_body(&stop, &symbol, &key, asset_class);

    let broker_order_id = match deps.client.place_order(&body).await {
        Ok(placed) => placed.broker_order_id,
        Err(err) => {
            // The order may already exist from an attempt that placed it and
            // died before recording. Resolve by our own derived key rather than
            // pattern-matching vendor error text we do not control.
            match deps.client.order_id_by_client_order_id(&key).await {
                Ok(Some(id)) => {
                    info!(
                        client_order_id = %w.client_order_id,
                        protective_key = %key,
                        "protective stop already resting at the broker; recording it"
                    );
                    metrics::counter!("protective_stop_recovered_total").increment(1);
                    id
                }
                _ => return fail(w, format!("place_order failed: {err}")),
            }
        }
    };

    match db::record_placed(&deps.pool, &w.client_order_id, &broker_order_id).await {
        Ok(true) => {
            info!(
                client_order_id = %w.client_order_id,
                instrument_id = %w.instrument_id,
                side = %stop.side,
                qty = %stop.qty,
                // From the BODY, not the plan: an equity stop is a plain `stop`
                // and carries no limit, which the plan always computes.
                order_type = ?body.order_type,
                stop_price = %stop.stop_price,
                limit_price = ?body.limit_price,
                broker_order_id = %broker_order_id,
                "protective stop placed"
            );
            metrics::counter!("protective_stops_placed_total").increment(1);
            Protected::Placed(broker_order_id)
        }
        Ok(false) => Protected::AlreadyPlaced,
        // The stop IS resting at the broker; only our note of it failed. That is
        // the benign direction -- the position is protected -- but it stays loud,
        // because until the row is updated every sweep re-attempts and re-resolves it.
        Err(err) => fail(w, format!("placed but not recorded: {err}")),
    }
}

fn fail(w: &db::Wanted, reason: String) -> Protected {
    warn!(
        client_order_id = %w.client_order_id,
        instrument_id = %w.instrument_id,
        filled_qty = %w.filled_qty,
        stop_px = %w.stop_px,
        reason = %reason,
        "POSITION UNPROTECTED: could not place its protective stop"
    );
    metrics::counter!("protective_stop_failures_total").increment(1);
    Protected::Failed(reason)
}
