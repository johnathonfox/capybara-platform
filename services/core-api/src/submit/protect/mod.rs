//! The post-fill protective stop (R-BL9): planning ([`plan`]), the durable
//! record ([`db`]), and the placement routine that turns one into the other.
//!
//! # Why this exists
//!
//! Principle #6 says every bot position is guarded by broker-held protection,
//! never an in-memory "mental stop". For equities that is an attached bracket
//! and this module is not involved. For crypto Alpaca refuses a bracket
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
}

/// One sweep pass. `wanted` counts rows examined, not problems.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ProtectStats {
    pub wanted: u64,
    pub placed: u64,
    pub not_settled: u64,
    pub failed: u64,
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
    metrics::describe_gauge!(
        "protective_stops_pending",
        "filled entries still wanting a protective stop after a sweep pass"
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
        Ok(Some(w)) => protect_one(deps, &w).await,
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

    let mut stats = ProtectStats::default();
    for w in &rows {
        stats.wanted += 1;
        match protect_one(deps, w).await {
            Protected::Placed(_) | Protected::AlreadyPlaced => stats.placed += 1,
            Protected::NotSettled => stats.not_settled += 1,
            Protected::Failed(_) => stats.failed += 1,
        }
    }
    // Positions still relying on the NEXT pass. This is the number worth
    // alerting on: a non-zero steady state means something is holding an
    // unprotected position.
    metrics::gauge!("protective_stops_pending").set(stats.failed as f64);
    stats
}

async fn protect_one(deps: &ProtectDeps, w: &db::Wanted) -> Protected {
    let status = Status::try_from(w.status).unwrap_or(Status::Unspecified);
    if !plan::should_protect(status, w.filled_qty) {
        return Protected::NotSettled;
    }

    // Past this line the position is live and unprotected, so every remaining
    // exit is a loud `Failed` that keeps the row flagged -- never a quiet
    // "nothing to do", which would retire the sweep's only record of it.
    let Some(venue) = deps
        .registry
        .get(&w.instrument_id)
        .and_then(|i| i.venues.get("alpaca").cloned())
    else {
        return fail(w, "instrument has no alpaca venue".to_string());
    };
    // TWO different symbols, and they differ for every crypto instrument.
    // Orders take the slashed `BTC/USD`; the positions endpoint answers to the
    // slashless `BTCUSD` (LESSONS). Using the order symbol for the position
    // read 404s, and `position_qty_available` maps a 404 to zero -- so it reads
    // as "no position to protect" and the sweep goes quiet on a live position.
    // Observed exactly that way on 2026-08-04.
    let symbol = venue.symbol.clone();
    let position_symbol = crate::submit::http::position_lookup_symbol(&venue);

    // Size against BROKER truth, not our ledger. Alpaca fee-shaves a crypto
    // buy, so a stop for the full filled quantity is rejected outright and the
    // position stays unprotected -- measured live on 2026-08-04, and the same
    // rule LESSONS already carries for the close path.
    let available = match deps.client.position_qty_available(&position_symbol).await {
        Ok(q) => q,
        Err(err) => return fail(w, format!("position lookup failed: {err}")),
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

    let key = plan::protective_client_order_id(&w.client_order_id, w.attempt);
    let body = plan::to_alpaca_body(&stop, &symbol, &key);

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
                stop_price = %stop.stop_price,
                limit_price = %stop.limit_price,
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
