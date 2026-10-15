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
//! # Two callers, one placement
//!
//! * The **fill trigger** (`oms::consume`) runs the instant an entry reaches a
//!   terminal status. This is what makes protection prompt.
//! * The **sweep** (`reconcile::sweep`) re-enumerates every entry that wanted a
//!   stop, one instrument at a time (#125). This is what makes protection
//!   eventual — covering a crash between fill and placement, a broker error, a
//!   rejected order, a fill whose Kafka offset was already committed, and a
//!   stop the broker stopped holding.
//!
//! Both funnel into the same `place_and_record`, so there is exactly one answer
//! to "what protects a filled entry" — the same reason `spec-engine` is one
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
use contracts::registry::{AssetClass, Registry};
use rust_decimal::Decimal;
use sqlx::PgPool;
use tracing::{info, warn};

use crate::submit::alpaca::{PositionSnapshot, TradingClient};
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
    /// The gateway's last-value quote cache, read alongside the broker's REST
    /// quote -- the same pair the order path gates on -- to tell whether a stop
    /// level is already through the market (#165). `None` means REST only.
    pub quote_cache: Option<redis::aio::MultiplexedConnection>,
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
    /// Wanted, not placed, and **not an alarm**: the broker refused because the
    /// position's balance is committed elsewhere — something is already selling
    /// it. The row stays flagged and the next sweep retries, exactly as
    /// [`Protected::Failed`] does; the only difference is that this is not
    /// reported as an unprotected position, because it is not one.
    ///
    /// The distinction exists because on 2026-09-16 the only alarm-level line
    /// of a six-hour live run was this case: a bot's close had cancelled the
    /// stop and sent its market sell, and the sweep's placement lost the race
    /// to it (`403 40310000 insufficient balance`). #168 closed the race for a
    /// bot exit; this closes the reporting gap for every other way a balance
    /// can be committed between a read and a placement — Alpaca settles cancels
    /// asynchronously (`pending_cancel`), so the window cannot be reasoned away.
    ///
    /// **Not a blind spot.** `nothing_to_protect` already treats the very same
    /// condition as an INFO when `qty_available` reads zero BEFORE a placement
    /// is attempted; this only makes the after-the-fact path agree with it. The
    /// standing guarantee is [`report_uncovered`] (#162), which judges active
    /// broker stops against the position and is indifferent to `qty_available`.
    /// A pass that reads zero up front makes no placement, so its read stays
    /// fresh and that warn is reached.
    Blocked(String),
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
    /// Rows that genuinely could NOT be protected. Alarm-worthy; keep it that
    /// way. A refusal because the balance is committed elsewhere is `blocked`.
    pub failed: u64,
    /// Rows whose placement the broker refused because the position's balance
    /// is already committed — being closed, or reserved by a resting order.
    /// Retried like a failure, reported like the non-event it is.
    pub blocked: u64,
    /// Positions the BROKER already guards. Expected to be the bulk of a
    /// healthy sweep once equities are visible at all.
    pub broker_holds: u64,
    /// Rows discharged this pass because the position is gone.
    pub retired: u64,
    /// Instruments whose position this pass read as partly UNCOVERED by live
    /// broker stops once it was done, with no row able to close the gap (#162).
    pub uncovered_instruments: u64,
    /// The candidate page itself could not be read, so no position was
    /// examined this pass. Never the same as "nothing to protect".
    pub read_failed: bool,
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
        "protective_stop_blocked_total",
        "protective stops the broker refused because the position's balance is committed elsewhere (a close in flight, or a resting order) -- NOT unprotected positions"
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
        "sweeps that hit a page limit, leaving some instruments or rows unattempted"
    );
    metrics::describe_counter!(
        "protective_stop_sweep_broker_reads_total",
        "orders+position read pairs the protection sweep took (one per read epoch)"
    );
    metrics::describe_counter!(
        "protective_stop_sweep_epoch_budget_spent_total",
        "sweep read epochs ended by SWEEP_LOCK_EPOCH_MS rather than a change, releasing the instrument lock"
    );
    metrics::describe_counter!(
        "protective_stop_sweep_rows_deferred_total",
        "rows left outside an instrument's rotating sweep window this pass, by instrument"
    );
    metrics::describe_counter!(
        "protective_stop_uncovered_positions_total",
        "sweep passes that ended with part of a bot position covered by no active broker stop and no row able to arm it, by instrument and reason (entry_still_filling: no more than a still-filling bracket/OTO entry's legs will cover on completion; no_row_can_arm: anything else)"
    );
    metrics::describe_counter!(
        "protective_stop_dormant_leg_discounted_total",
        "sweep rows judged unprotected only because a still-filling bracket/OTO entry's dormant stop leg no longer counts as protection (with it, the position would have read as covered; F-20), by instrument"
    );
    metrics::describe_counter!(
        "protective_stop_list_lag_unresolved_total",
        "fill-trigger sweeps run while the broker's order list still showed a bracket entry live that the trade stream had reported ended part filled, after waiting FILL_PROTECTION_LIST_CATCH_UP_MS (F-26)"
    );
    metrics::describe_counter!(
        "protective_stop_multileg_unpaired_total",
        "sweep reads holding a live bracket/OTO entry whose legs could not be paired by created_at, so its dormant legs were judged by the unpaired bound (F-20), by instrument"
    );
}

/// Place the protective stop for one entry, if it needs one.
///
/// The fill trigger's entry point: the caller names an order, and this re-reads
/// the ledger and applies its own settled-ness check — so no caller has to
/// decide for itself whether a given lifecycle event warrants protection.
pub async fn ensure_protected(deps: &ProtectDeps, client_order_id: &str) -> Protected {
    match db::wanted(&deps.pool, client_order_id).await {
        Ok(Some(w)) => protect_filled(deps, &w).await,
        // `F-37`. Not an entry that wants protection, but it may have been
        // guarding one (a bracket leg). Spawned, not awaited like the fill
        // trigger: it is only an earlier look than the periodic sweep, which
        // stays the backstop if this task is lost on shutdown, and awaited
        // it would let a burst of cancels (a panic flatten) stall the OMS
        // behind up to `FILL_PROTECTION_LIST_CATCH_UP_MS` each.
        Ok(None) => {
            let deps = deps.clone();
            let order_id = client_order_id.to_string();
            tokio::spawn(async move {
                protect_after_order_ended(&deps, &order_id).await;
            });
            Protected::NotSettled
        }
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
/// Works one INSTRUMENT at a time (#125): its rows share one read of the
/// symbol's orders and position, taken under the instrument lock and redone
/// after anything the pass changes. See [`sweep_instrument`]. Instruments come
/// least recently swept first ([`db::sweep_page`]), so a new entry is never
/// kept off the page by a long-lived one.
///
/// Never returns `Err` — a sweep that dies on one bad row stops protecting
/// every other one.
pub async fn sweep_unprotected(deps: &ProtectDeps) -> ProtectStats {
    let page =
        match db::sweep_page(&deps.pool, db::SWEEP_LIMIT, db::SWEEP_ROWS_PER_INSTRUMENT).await {
            Ok(page) => page,
            Err(err) => {
                warn!(error = %err, "unprotected-position sweep query failed");
                metrics::counter!("protective_stop_failures_total").increment(1);
                return ProtectStats {
                    read_failed: true,
                    ..ProtectStats::default()
                };
            }
        };
    if page.truncated {
        // Never a silent cap: a truncated pass means some instrument was not
        // even looked at this round. The rotation reaches it on a later one.
        warn!(
            limit = db::SWEEP_LIMIT,
            "unprotected-position sweep hit its instrument page limit; some went unattempted"
        );
        metrics::counter!("protective_stop_sweep_truncated_total").increment(1);
    }

    let mut stats = ProtectStats::default();
    for group in &page.groups {
        if group.deferred > 0 {
            // The window rotates, so these rows lead a later pass; named and
            // counted so a persistently oversized instrument is visible.
            warn!(
                instrument_id = %group.instrument_id,
                deferred = group.deferred,
                limit = db::SWEEP_ROWS_PER_INSTRUMENT,
                "unprotected-position sweep deferred rows on this instrument to a later pass"
            );
            metrics::counter!(
                "protective_stop_sweep_rows_deferred_total",
                "instrument_id" => group.instrument_id.clone()
            )
            .increment(group.deferred as u64);
        }
        let (results, uncovered) = sweep_instrument(deps, group).await;
        if uncovered {
            stats.uncovered_instruments += 1;
        }
        let mut decided_rows = Vec::with_capacity(results.len());
        for (row, (outcome, decided)) in group.rows.iter().zip(results) {
            stats.wanted += 1;
            match outcome {
                Protected::Placed(_) | Protected::AlreadyPlaced => stats.placed += 1,
                Protected::NotSettled => stats.not_settled += 1,
                Protected::Failed(_) => stats.failed += 1,
                Protected::Blocked(_) => stats.blocked += 1,
                Protected::BrokerHolds => stats.broker_holds += 1,
                Protected::Retired => stats.retired += 1,
            }
            if decided {
                decided_rows.push(row.clone());
            }
        }
        // Rotation bookkeeping only. A failure here costs fairness on the next
        // pass, never protection, so it must not abort this one.
        //
        // ONLY rows a completed read epoch decided (#161 review). A row left
        // unexamined -- a busy lock, a failed read, an epoch that ended
        // mid-group -- keeps its old stamp, so its instrument leads the next
        // page. Stamping everything sent the most contended instrument to the
        // back of the rotation every pass.
        if let Err(err) = db::mark_swept(&deps.pool, &decided_rows).await {
            warn!(
                instrument_id = %group.instrument_id,
                error = %err,
                "could not record the sweep rotation; this instrument may lead the next pass again"
            );
        }
    }
    // Positions still relying on the NEXT pass. This is the number worth
    // alerting on: a non-zero steady state means something is holding an
    // unprotected position.
    metrics::gauge!("protective_stops_pending").set(stats.failed as f64);
    stats
}

/// The two broker symbols and the asset class one instrument's protection
/// needs. The symbols differ for every crypto instrument: orders take the
/// slashed `BTC/USD`, while the positions endpoint answers to the slashless
/// `BTCUSD` (LESSONS). Using the order symbol for the position read 404s, and
/// a 404 read as "nothing to protect" silenced the sweep over a live position
/// on 2026-08-04.
struct InstrumentCtx {
    symbol: String,
    position_symbol: String,
    /// Carried to `to_alpaca_body`: a crypto re-arm must be a `stop_limit`
    /// (Alpaca refuses a plain `stop` there) while an equity re-arm must NOT be.
    asset_class: AssetClass,
}

fn instrument_ctx(deps: &ProtectDeps, instrument_id: &str) -> Result<InstrumentCtx, String> {
    let instrument = deps
        .registry
        .instrument(instrument_id)
        .ok_or_else(|| "instrument is not in the registry".to_string())?;
    let venue = instrument
        .venues
        .get("alpaca")
        .ok_or_else(|| "instrument has no alpaca venue".to_string())?;
    Ok(InstrumentCtx {
        symbol: venue.symbol.clone(),
        position_symbol: crate::submit::http::position_lookup_symbol(venue),
        asset_class: instrument.asset_class,
    })
}

/// One read of what the broker holds for an instrument.
struct BrokerReads {
    open_orders: Vec<Box<serde_json::value::RawValue>>,
    /// `None` is a 404: the broker holds no position.
    position: Option<PositionSnapshot>,
}

/// ORDERS FIRST, then the position (#79). A close that fills between the two
/// reads then shows as no position (retire); one still resting has already
/// reserved the quantity, so `qty_available` is 0 and nothing is placed.
/// Reading the position first left a window where the close filled after it
/// and the stop landed on a flat account.
async fn read_broker(deps: &ProtectDeps, ctx: &InstrumentCtx) -> Result<BrokerReads, String> {
    metrics::counter!("protective_stop_sweep_broker_reads_total").increment(1);
    // The slashed, submission-time symbol -- the same one a cancel is issued
    // against (`cancel_scope::cancel_scope_symbol`).
    //
    // `list_LIVE_orders_for_symbol`, NOT the `status=open` variant: a bracket's
    // stop leg is `held` while its take-profit is `new`, and Alpaca's `open`
    // filter drops `held`. Reading protection off that set called a guarded
    // position unprotected (measured live 2026-08-21).
    let open_orders = deps
        .client
        .list_live_orders_for_symbol(&ctx.symbol)
        .await
        .map_err(|err| format!("open-order lookup failed: {err}"))?;
    // NOT `position_qty_available`, which folds a 404 into zero and so cannot
    // tell a closed position from an equity whose bracket has reserved every
    // unit. Retiring on that confusion would delete the sweep's only record of
    // a live position.
    let position = deps
        .client
        .position_snapshot(&ctx.position_symbol)
        .await
        .map_err(|err| format!("position lookup failed: {err}"))?;
    Ok(BrokerReads {
        open_orders,
        position,
    })
}

/// Default for `SWEEP_LOCK_EPOCH_MS`: how long one read epoch may go on
/// deciding rows, counted from the END of its broker read, before the sweep
/// releases the lock at the next row boundary.
///
/// Counted after the read, not from the lock: on paper the paced orders +
/// position pair alone takes ~1s, and a budget that included it ended every
/// epoch after one row -- undoing the one-read-per-instrument saving (measured
/// live, 2026-09-16).
///
/// Must sit well under `PANIC_INSTRUMENT_LOCK_WAIT_MS` (3000ms), because panic
/// and flatten-all wait only that long and then act WITHOUT the lock.
///
/// **Worst-case hold, counted per paced call at the default 300ms
/// (`REST_MIN_INTERVAL_MS`):**
/// - the epoch's read pair, orders then position: 2 calls, 600ms;
/// - this budget: 500ms;
/// - the ONE step started before the budget was spent. A step is either a
///   recorded-stop lookup by id (1 call), or a row's decision, at most: the
///   placement, its recovery lookup after a failed placement, and the #168
///   balance re-read after a refused one -- 3 calls, 900ms. A stale
///   extended-exit reclaim cancel is the only other call a row makes, and only
///   on a zero `qty_available`, where nothing is placed.
///
/// That is about 2000ms plus network latency, leaving roughly 1000ms against
/// the 3000ms panic wait, and a refused placement is the rare case.
///
/// **Since `F-20` a by-id lookup is a step of its own**, checked against this
/// budget before it starts exactly as a row's decision is ([`next_lookup`]).
/// So resolving the other rows' off-page stops before a SHORT row may arm
/// adds steps to an epoch, never calls to the one step that overruns it; the
/// arithmetic above holds however many stops are off the page. Before, a row's
/// own lookup ran inside the row, ahead of its 3 calls (2300ms).
///
/// **The one decision taken past the budget without the check** is a row's
/// whose own recorded stop is live, or whose own by-id lookup failed this pass:
/// it makes no broker call (`BrokerHolds`, a ledger-only retirement, or a
/// failure), so it adds nothing above. Every check that
/// precedes a broker call stays.
///
/// **The #165 marketability check adds nothing here:** its quote (a cache
/// read, and the paced REST quote only when the cache is stale) and, for
/// equities, the session clock are read BEFORE the lock ([`MarketView`]).
/// Reading them inside it would add up to two paced calls plus the 250ms cache
/// timeout, about 850ms: nearly the whole margin. Pacer contention from bots
/// stretches every paced call, and a single call that hangs to its HTTP
/// timeout outlasts any budget; both were true of the per-row lock before #125
/// too.
pub const DEFAULT_SWEEP_LOCK_EPOCH_MS: u64 = 500;

/// A held instrument lock and the broker read taken under it (#79, #125).
///
/// Every sweep decision is made on the read of the epoch it runs in, and an
/// epoch ends -- releasing the lock -- when a row changes anything, or when the
/// epoch's budget is spent. So the lock is never held for a whole group, and
/// nothing is decided on a read older than the last change.
struct Epoch {
    _lock: db::InstrumentLock,
    /// The read, plus every recorded stop of the group this pass has seen
    /// live (`F-20`): those found by id or listed on an earlier epoch's page,
    /// carried in when the epoch starts; those found by id during it,
    /// appended when found. Never one id twice ([`plan::with_found_live`]).
    reads: BrokerReads,
    /// The ids in `reads.open_orders` ([`plan::listed_ids`]), kept beside it.
    listed: std::collections::HashSet<String>,
    /// When the read completed; the budget runs from here.
    started: std::time::Instant,
    /// Steps taken in this epoch: rows decided and by-id lookups made. An
    /// epoch always takes at least one, so a budget smaller than one read can
    /// never stall the sweep.
    steps: usize,
}

/// Recorded protective orders missing from the symbol's page, by broker id,
/// as their single by-id lookup this pass answered (`F-20`): the state, or the
/// lookup's error. Kept across epochs, so no id is looked up twice in a pass.
type OffPage = std::collections::HashMap<String, Result<plan::RecordedStop, String>>;

/// One instrument's rows, sharing broker reads across READ EPOCHS (#125).
/// Returns an outcome per row, in row order.
///
/// **An epoch** takes the instrument lock (#79), reads orders then position
/// once, and decides rows from that read while nothing has changed. It ends,
/// releasing the lock, the moment a row mutates -- a placement or its attempt,
/// a cancel, a cleared dead stop, a retirement -- once that mutation is done,
/// or when `SWEEP_LOCK_EPOCH_MS` is spent. The next row that needs the broker
/// starts a new epoch: lock, then read again.
///
/// So every decision is made on a read taken under the lock, nothing acts on
/// a read older than the last change, a hold is bounded by one read epoch plus
/// the mutation that ends it (as before #125 it was one row), and a group
/// where nothing changes still costs a single read.
///
/// **Waiters get their turn.** Close, panic and flatten-all POLL for the lock
/// ([`db::lock_instrument`]), so the sweep yields longer than their poll
/// interval before re-taking it. It never waits itself: a busy instrument ends
/// the group for this pass, with no further broker call.
///
/// **Off-page recorded stops (`F-20`).** On a busy symbol an old live GTC stop
/// falls out of the newest-orders page, so its row looks it up by id. A live
/// recorded stop is coverage for EVERY row on its side, not only its owner:
/// judged without it, another row arms beside it. On a LONG `qty_available`
/// caps that arm, since a resting sell stop reserves its shares. On a SHORT
/// nothing does -- a buy stop reserves none -- so the arm goes past the
/// position and a run-up flips it long. So:
/// - each lookup is a step of its own under the epoch budget, made at most
///   once per pass ([`OffPage`]); a live body joins the epoch's read and
///   `found_live`;
/// - every new epoch carries into its read each recorded stop of the group
///   this pass has seen live: found by id (`found_live`), or listed on an
///   earlier epoch's page (`listed_live`) -- the re-read page can miss either.
///   One the new page lists is taken from the page, never counted twice;
/// - on a SHORT, a row without a live stop of its own -- the only kind that
///   can arm -- first has every remaining row's off-page stop looked up
///   ([`next_lookup`]). So a short row never arms beside a recorded stop of
///   the group that this pass has seen live, whichever row owns it, in
///   whatever order the rows run, across epoch boundaries;
/// - on a SHORT, while another row's recorded stop on its side is known only
///   by a lookup that FAILED this pass (or a remaining row's is somehow
///   unresolved), a row that would arm does not: it fails loudly and stays
///   for the next pass ([`unresolved_stop`]). That stop may be live;
/// - on a LONG, a row looks up only its own recorded stop, as before `F-20`:
///   waiting on the others' lookups would only delay a new fill's stop, and
///   under lock contention by a whole pass;
/// - a row whose own recorded stop is live, or whose own lookup failed, is
///   decided without the budget check: its decision makes no broker call.
///
/// A carried stop may have filled or been cancelled since it was seen. At
/// worst a row under-arms for one pass, and the next pass's own read and
/// lookups correct it; the alternative is a short flipped long. Recorded stops
/// of rows outside this pass's window are not seen at all.
///
/// Each outcome comes with whether the row was DECIDED: settled rows, only
/// when a read epoch examined them and the outcome is not a failure; unsettled
/// rows, whenever they were reached, since they need no broker read. Only
/// decided rows advance the rotation.
async fn sweep_instrument(
    deps: &ProtectDeps,
    group: &db::SweepGroup,
) -> (Vec<(Protected, bool)>, bool) {
    let rows = &group.rows;
    let settled: Vec<bool> = rows
        .iter()
        .map(|w| {
            plan::should_protect(
                Status::try_from(w.status).unwrap_or(Status::Unspecified),
                w.filled_qty,
            )
        })
        .collect();
    let keys: Vec<(&str, i16, bool)> = rows
        .iter()
        .zip(&settled)
        .map(|(w, s)| (w.instrument_id.as_str(), w.side, *s))
        .collect();
    let superseding = plan::superseding_row(&keys);
    // Nothing has filled: no lock, no broker call, and nothing left to decide.
    if !settled.contains(&true) {
        return (vec![(Protected::NotSettled, true); rows.len()], false);
    }
    // #162. Rows NOT superseded go first, then superseded ones, each oldest
    // first. The newest filled entry arms its own fill before anything else, so
    // a superseded row -- which arms only what is still uncovered, at the newest
    // level -- finds that stop already counted, and one whose trade is over
    // (#80) finds the position covered and arms nothing.
    let order: Vec<usize> = (0..rows.len())
        .filter(|&j| superseding[j].is_none())
        .chain((0..rows.len()).filter(|&j| superseding[j].is_some()))
        .collect();
    let mut outcomes: Vec<Option<(Protected, bool)>> = vec![None; rows.len()];
    // Past this point a settled row may be a live position the sweep must
    // account for, so every early exit is a loud `Failed` for it -- never a
    // quiet "nothing to do", which would read as a clean sweep -- and none of
    // the rows from position `from` of `order` on counts as decided.
    let unexamined =
        |outcomes: &mut Vec<Option<(Protected, bool)>>, from: usize, reason: Option<&str>| {
            for &j in &order[from..] {
                outcomes[j] = Some(match reason {
                    Some(reason) if settled[j] => (fail(&rows[j], reason.to_string()), false),
                    _ => (Protected::NotSettled, false),
                });
            }
        };
    let finish = |outcomes: Vec<Option<(Protected, bool)>>| {
        outcomes
            .into_iter()
            .map(|o| o.expect("every row is decided or marked unexamined"))
            .collect::<Vec<_>>()
    };
    let ctx = match instrument_ctx(deps, &group.instrument_id) {
        Ok(ctx) => ctx,
        Err(reason) => {
            unexamined(&mut outcomes, 0, Some(&reason));
            return (finish(outcomes), false);
        }
    };
    let budget = std::time::Duration::from_millis(common::config::env_parse(
        "SWEEP_LOCK_EPOCH_MS",
        DEFAULT_SWEEP_LOCK_EPOCH_MS,
    ));
    // #165. Before any lock: see `MarketView`. Once per group; a group that
    // runs long lets the quote age into "unchecked", never into a wrong verdict.
    let market = market_view(deps, &ctx, &group.instrument_id).await;

    let mut epoch: Option<Epoch> = None;
    let mut epochs_started = 0usize;
    // `F-20`, all kept across epochs (see the doc above): every off-page
    // recorded stop's lookup this pass; the bodies of those found live; and
    // the bodies of the group's recorded stops a page listed live.
    let mut off_page = OffPage::new();
    let mut found_live: Vec<Box<serde_json::value::RawValue>> = Vec::new();
    let mut listed_live: Vec<Box<serde_json::value::RawValue>> = Vec::new();
    let recorded: std::collections::HashSet<&str> = rows
        .iter()
        .filter_map(|w| w.protective_order_id.as_deref())
        .collect();
    for (at, &i) in order.iter().enumerate() {
        let w = &rows[i];
        if !settled[i] {
            outcomes[i] = Some((Protected::NotSettled, true));
            continue;
        }
        // One STEP per turn: a by-id lookup row `i` still needs, or, once it
        // needs none, its decision. The budget is checked before every step
        // that can make a broker call, so none starts past it but the rest of
        // the one step that began inside it.
        loop {
            // A row whose own stop rests, or whose own lookup failed, makes no
            // broker call (see `DEFAULT_SWEEP_LOCK_EPOCH_MS`): ending the
            // epoch first would only cost another read pair.
            let free = epoch
                .as_ref()
                .is_some_and(|e| decides_without_a_call(w, e, &off_page));
            if !free
                && epoch
                    .as_ref()
                    .is_some_and(|e| e.steps > 0 && e.started.elapsed() >= budget)
            {
                epoch = None;
                metrics::counter!("protective_stop_sweep_epoch_budget_spent_total").increment(1);
            }
            if epoch.is_none() {
                if epochs_started > 0 {
                    // Let a waiter polling at `LOCK_POLL_INTERVAL` take the
                    // lock between two of our epochs.
                    tokio::time::sleep(db::LOCK_POLL_INTERVAL * 2).await;
                }
                epochs_started += 1;
                match begin_epoch(
                    deps,
                    &ctx,
                    &group.instrument_id,
                    &recorded,
                    &mut found_live,
                    &mut listed_live,
                )
                .await
                {
                    Ok(Some(started)) => {
                        report_unpaired(&group.instrument_id, &started.reads);
                        epoch = Some(started);
                    }
                    Ok(None) => {
                        info!(
                            instrument_id = %group.instrument_id,
                            rows_left = order.len() - at,
                            "instrument busy (a close, panic or placement holds it); retrying next pass"
                        );
                        unexamined(&mut outcomes, at, None);
                        return (finish(outcomes), false);
                    }
                    // The same failure answers every remaining row: re-asking
                    // a broker that just failed, once per row, is what #125
                    // removes. The next pass reads again.
                    Err(reason) => {
                        unexamined(&mut outcomes, at, Some(&reason));
                        return (finish(outcomes), false);
                    }
                }
            }
            let current = epoch.as_mut().expect("an epoch was just started");
            let rest = order[at + 1..]
                .iter()
                .filter(|&&j| settled[j])
                .map(|&j| &rows[j]);
            match next_lookup(w, rest, current, &off_page) {
                Some(id) => {
                    look_up_off_page(deps, id, current, &mut off_page, &mut found_live).await;
                }
                None => break,
            }
        }
        let current = epoch.as_mut().expect("the step loop leaves an epoch");
        let arm_at = superseding[i].map(|newest| rows[newest].stop_px);
        let others = order
            .iter()
            .enumerate()
            .filter(|&(k, &j)| k != at && settled[j])
            .map(|(k, &j)| (&rows[j], k > at));
        let unresolved = unresolved_stop(w, others, current, &off_page);
        let (outcome, changed) = sweep_row(
            deps,
            &ctx,
            w,
            arm_at,
            &current.reads,
            &market,
            &off_page,
            unresolved,
        )
        .await;
        current.steps += 1;
        if changed {
            // Released here, after the mutation is done.
            epoch = None;
        }
        // `Blocked` sits with `Failed`, not with the decided outcomes: both
        // leave the row wanting a stop, so neither may advance the rotation
        // cursor past it. The difference between them is what gets REPORTED,
        // never whether the row is retried.
        let decided = !matches!(outcome, Protected::Failed(_) | Protected::Blocked(_));
        outcomes[i] = Some((outcome, decided));
    }
    let uncovered = epoch
        .as_ref()
        .is_some_and(|e| report_uncovered(group, &settled, &e.reads));
    (finish(outcomes), uncovered)
}

/// Whether the broker position on this read is SHORT: the side where a
/// protective buy stop reserves nothing, so `qty_available` caps no arm and
/// only the stops a row counts do (`F-20`, #162).
fn is_short(reads: &BrokerReads) -> bool {
    reads
        .position
        .as_ref()
        .is_some_and(|p| p.qty < Decimal::ZERO)
}

/// Whether row `w`'s decision makes no broker call on what `epoch` knows: its
/// own recorded stop is LIVE (listed in the read, carried in or appended
/// included, or found live by id this pass), so the row is `BrokerHolds` or
/// retired; or its own by-id lookup failed this pass, so the row fails. Either
/// way only the ledger can change.
fn decides_without_a_call(w: &db::Wanted, epoch: &Epoch, off_page: &OffPage) -> bool {
    let Some(id) = w.protective_order_id.as_deref() else {
        return false;
    };
    match plan::recorded_stop_in(&epoch.reads.open_orders, id) {
        Some(state) => state == plan::RecordedStop::Live,
        None => matches!(
            off_page.get(id),
            Some(Ok(plan::RecordedStop::Live)) | Some(Err(_))
        ),
    }
}

/// The by-id lookup row `w` needs before it may be decided (`F-20`), if any.
/// One per call: the caller makes it as a step of its own, under the epoch
/// budget, and asks again.
///
/// - Its own recorded stop, when the read misses it: absent from a page is
///   not evidence it is dead.
/// - On a SHORT only, and unless that stop is live: the next of `rest` (the
///   settled rows still to run) whose recorded stop the read misses. A row
///   without a live stop of its own is the only kind that can arm, and on a
///   short nothing but the stops it counts caps the arm: one only its owner's
///   lookup would find counts too. A row whose own stop rests is
///   `BrokerHolds`, or retired, whatever else rests; a row whose own lookup
///   failed fails. Neither waits.
/// - On a LONG, nothing more, as before `F-20`: a resting sell stop reserves
///   its shares, so `qty_available` already caps the arm, and waiting on the
///   other rows' lookups would only hold a new fill's stop back -- under lock
///   contention, past the pass.
///
/// `None` while the broker holds no position: every row retires on that read,
/// and before `F-20` none made a lookup there either.
fn next_lookup<'a>(
    w: &'a db::Wanted,
    rest: impl Iterator<Item = &'a db::Wanted>,
    epoch: &Epoch,
    off_page: &OffPage,
) -> Option<&'a str> {
    epoch.reads.position.as_ref()?;
    let unresolved = |id: &str| !epoch.listed.contains(id) && !off_page.contains_key(id);
    let own = w.protective_order_id.as_deref();
    if let Some(id) = own.filter(|id| unresolved(id)) {
        return Some(id);
    }
    if !is_short(&epoch.reads) {
        return None;
    }
    let may_arm = match own {
        None => true,
        Some(id) => match plan::recorded_stop_in(&epoch.reads.open_orders, id) {
            Some(state) => state != plan::RecordedStop::Live,
            None => {
                matches!(off_page.get(id), Some(Ok(state)) if *state != plan::RecordedStop::Live)
            }
        },
    };
    if !may_arm {
        return None;
    }
    rest.filter_map(|r| r.protective_order_id.as_deref())
        .find(|id| unresolved(id))
}

/// On a SHORT, why row `w` must not ARM on this read (`F-20`): another settled
/// row on its side owns a recorded stop this pass could not resolve. Either
/// that stop's by-id lookup failed (a 5xx, a 429, a timeout -- whichever row
/// it belongs to, decided or not), or a row still to run has one neither the
/// read lists nor a lookup answered ([`next_lookup`] makes that lookup; this
/// does not take it on trust). Such a stop may be live, and on a short
/// nothing else caps a buy stop placed beside it.
///
/// `others` is every other settled row, with whether it is still to run. A
/// row already decided whose stop is neither listed nor looked up was listed
/// on an earlier page as not live: one listed live is carried in.
///
/// `None` on a long: `qty_available` caps the arm, a resting sell stop
/// reserving its shares.
fn unresolved_stop<'a>(
    w: &db::Wanted,
    others: impl Iterator<Item = (&'a db::Wanted, bool)>,
    epoch: &Epoch,
    off_page: &OffPage,
) -> Option<String> {
    if !is_short(&epoch.reads) {
        return None;
    }
    for (r, to_run) in others {
        let Some(id) = r.protective_order_id.as_deref() else {
            continue;
        };
        if r.side != w.side || epoch.listed.contains(id) {
            continue;
        }
        match off_page.get(id) {
            Some(Ok(_)) => {}
            Some(Err(err)) => {
                return Some(format!(
                    "{}'s recorded protective order {id} could not be looked up this pass: {err}",
                    r.client_order_id
                ))
            }
            None if to_run => {
                return Some(format!(
                    "{}'s recorded protective order {id} was neither listed nor looked up",
                    r.client_order_id
                ))
            }
            None => {}
        }
    }
    None
}

/// Look one recorded stop missing from the page up by id: one paced call, and
/// one step of `epoch`. The answer is kept in `off_page` whatever it is; a
/// LIVE body also joins the epoch's read, so every row after this step counts
/// it, and `found_live`, so every later epoch does (`F-20`). An error is kept
/// too and fails the stop's row when it is decided, as before `F-20`, and on
/// a short any row of its side that would arm ([`unresolved_stop`]); it is
/// not retried this pass.
async fn look_up_off_page(
    deps: &ProtectDeps,
    id: &str,
    epoch: &mut Epoch,
    off_page: &mut OffPage,
    found_live: &mut Vec<Box<serde_json::value::RawValue>>,
) {
    let state = match deps.client.order_by_id(id).await {
        Ok(found) => {
            let state = plan::recorded_stop_from_status(
                found.as_ref().and_then(|(o, _)| o.status.as_deref()),
                found.as_ref().and_then(|(o, _)| o.filled_qty.as_deref()),
            );
            if let (plan::RecordedStop::Live, Some((_, body))) = (state, found) {
                epoch.listed.insert(id.to_string());
                epoch.reads.open_orders.push(body.clone());
                found_live.push(body);
            }
            Ok(state)
        }
        Err(err) => Err(err.to_string()),
    };
    off_page.insert(id.to_string(), state);
    epoch.steps += 1;
}

/// Name exposure no active broker stop covers once every row has had its turn
/// (#162). Only on a read the pass has NOT changed since: after a placement
/// the sweep holds no fresh read, and the next pass -- which makes no change
/// over a gap it cannot close -- reports it. Only for a position a settled row
/// on this instrument opened, so an unrelated manual position raises nothing.
///
/// A gap that survives every row is one no row can close: each arms at most
/// its own fill and `qty_available`, and a row whose own stop rests is done
/// (an undersized one is not re-sized; cancelling a live stop to replace it
/// would open an unprotected window of its own).
///
/// **Coverage is [`plan::coverage`]'s active quantity (`F-20`)**: a still-filling
/// bracket/OTO entry's dormant leg does not count. The gap is labelled
/// `entry_still_filling` when it is no more than what such an entry has
/// already filled (its legs cover that once it completes), else
/// `no_row_can_arm`.
///
/// **Recorded stops found live by id are credited** (`F-20`): on a busy
/// symbol an old live GTC stop falls out of the newest-500 page, its row's
/// lookup finds it, and judging the page alone named a covered position
/// uncovered. `reads` already holds every one this pass found -- each epoch
/// carries in those found before it, and those an earlier page listed live,
/// and appends those found during it (see [`sweep_instrument`]) -- so the
/// report credits them with no paced call of its own.
fn report_uncovered(group: &db::SweepGroup, settled: &[bool], reads: &BrokerReads) -> bool {
    let Some(position) = reads.position.as_ref() else {
        return false;
    };
    let entry_side = if position.qty.is_sign_negative() {
        "sell"
    } else {
        "buy"
    };
    let owned = group
        .rows
        .iter()
        .zip(settled)
        .any(|(w, s)| *s && plan::side_str(w.side) == entry_side);
    if !owned {
        return false;
    }
    let orders = &reads.open_orders;
    if plan::protection_state(
        orders,
        position.qty,
        entry_side,
        plan::coverage_tolerance_pct_from_env(),
    ) != plan::ProtectionState::Unprotected
    {
        return false;
    }
    let coverage = plan::coverage(orders, entry_side).unwrap_or_default();
    let uncovered = coverage.uncovered(position.qty, entry_side);
    let reason = if uncovered <= coverage.pending_fill {
        "entry_still_filling"
    } else {
        "no_row_can_arm"
    };
    warn!(
        instrument_id = %group.instrument_id,
        position_qty = %position.qty,
        uncovered_qty = %uncovered,
        dormant_qty = %coverage.dormant,
        pending_fill = %coverage.pending_fill,
        reason,
        "POSITION PARTLY UNPROTECTED: active broker stops do not cover it and no row can arm the rest"
    );
    metrics::counter!(
        "protective_stop_uncovered_positions_total",
        "instrument_id" => group.instrument_id.clone(),
        "reason" => reason
    )
    .increment(1);
    true
}

/// `F-20`'s pairing fell back for this read: a live bracket/OTO entry on the
/// position's side has no mate sharing its `created_at`, so its dormant legs
/// were bounded the unpaired way (see [`plan::coverage`]). Every captured
/// group pairs; this says when the broker's frames stop doing so. Sweep only:
/// the display route judges by the same rule and says nothing.
fn report_unpaired(instrument_id: &str, reads: &BrokerReads) {
    let Some(position) = reads.position.as_ref() else {
        return;
    };
    if position.qty.is_zero() {
        return;
    }
    let entry_side = if position.qty.is_sign_negative() {
        "sell"
    } else {
        "buy"
    };
    let Some(coverage) = plan::coverage(&reads.open_orders, entry_side) else {
        return;
    };
    if coverage.unpaired_parents > 0 {
        warn!(
            instrument_id,
            unpaired_parents = coverage.unpaired_parents,
            dormant_qty = %coverage.dormant,
            "a live bracket/OTO entry's legs could not be paired by created_at; its dormant legs are judged by the unpaired bound"
        );
        metrics::counter!(
            "protective_stop_multileg_unpaired_total",
            "instrument_id" => instrument_id.to_string()
        )
        .increment(1);
    }
}

/// Take the instrument lock without waiting and read the broker under it.
/// `Ok(None)`: someone else holds the lock.
///
/// Carried into the read (`F-20`), with no paced call: `found_live`, the
/// recorded stops earlier epochs of this pass found live by id, and
/// `listed_live`, those of `recorded` (the group's recorded stops) an earlier
/// page listed live. A re-read page can miss either -- the first was never on
/// it; the second falls off when newer orders push it past the newest 500 --
/// and a row judged on it alone would arm beside them. An order the new page
/// lists is taken from the page and none is counted twice: the merge is by id
/// ([`plan::with_found_live`]). An order the new page lists in any status is
/// first dropped from both carries ([`plan::drop_listed`]): a stop it lists
/// canceled or filled is not carried as live again. This page's live recorded
/// stops then join `listed_live` first, their bodies the newest.
async fn begin_epoch(
    deps: &ProtectDeps,
    ctx: &InstrumentCtx,
    instrument_id: &str,
    recorded: &std::collections::HashSet<&str>,
    found_live: &mut Vec<Box<serde_json::value::RawValue>>,
    listed_live: &mut Vec<Box<serde_json::value::RawValue>>,
) -> Result<Option<Epoch>, String> {
    let lock = match db::try_lock_instrument(&deps.pool, instrument_id).await {
        Ok(Some(lock)) => lock,
        Ok(None) => return Ok(None),
        Err(err) => return Err(format!("instrument lock failed: {err}")),
    };
    let mut reads = read_broker(deps, ctx).await?;
    // The newer read wins for every order it lists, whatever its status: a
    // carried stop this page lists canceled or filled is dropped from both
    // carries, so it cannot return as live when a later page misses it.
    plan::drop_listed(found_live, &reads.open_orders);
    plan::drop_listed(listed_live, &reads.open_orders);
    *listed_live = plan::with_found_live(
        &plan::live_with_ids(&reads.open_orders, recorded),
        listed_live,
    );
    let carried: Vec<_> = found_live
        .iter()
        .chain(listed_live.iter())
        .cloned()
        .collect();
    reads.open_orders = plan::with_found_live(&reads.open_orders, &carried);
    let listed = plan::listed_ids(&reads.open_orders);
    Ok(Some(Epoch {
        _lock: lock,
        reads,
        listed,
        started: std::time::Instant::now(),
        steps: 0,
    }))
}

/// Decide and act on one sweep row from a shared broker read. The `bool` is
/// whether this row CHANGED anything -- broker or ledger -- that makes the
/// shared read stale for the rows after it.
///
/// `superseded_at`: for a superseded row, the NEWEST filled same-side entry's
/// stop level, which it arms at instead of its own stale one (#162, #80).
///
/// `off_page`: this pass's by-id lookups of recorded stops missing from the
/// symbol's page (`F-20`). The caller has already made every one this row
/// needs ([`next_lookup`]), each as its own step under the epoch budget, so
/// this makes none; a stop one found live is already in `reads`.
///
/// `unresolved`: on a short, another row's recorded stop this pass could not
/// resolve ([`unresolved_stop`]). A row that would arm fails instead, before
/// any change, and stays for the next pass.
#[allow(clippy::too_many_arguments)] // `unresolved` is one more independent input from the step loop; bundling it with `off_page` would only move both a level down.
async fn sweep_row(
    deps: &ProtectDeps,
    ctx: &InstrumentCtx,
    w: &db::Wanted,
    superseded_at: Option<Decimal>,
    reads: &BrokerReads,
    market: &MarketView,
    off_page: &OffPage,
    unresolved: Option<String>,
) -> (Protected, bool) {
    // `F-7`. Ask the BROKER what it holds, rather than asking our own
    // submission metadata what we once intended. That one substitution closes
    // both halves: an equity that lost its bracket legs becomes visible, and a
    // position that has closed becomes retirable.
    let Some(position) = reads.position.clone() else {
        return retired(retire(deps, w, &ctx.position_symbol, "broker holds no position").await);
    };
    let entry_side = plan::side_str(w.side);
    let tolerance = plan::coverage_tolerance_pct_from_env();
    // Where this row's recorded protective order stands. Not being in the
    // symbol's newest-orders page is not evidence it is dead -- an old live GTC
    // stop can fall out of it -- so it was asked for by id.
    let recorded = match w.protective_order_id.as_deref() {
        None => None,
        Some(id) => match plan::recorded_stop_in(&reads.open_orders, id) {
            Some(state) => Some((id, state)),
            None => match off_page.get(id) {
                Some(Ok(state)) => Some((id, *state)),
                Some(Err(err)) => {
                    return (
                        fail(w, format!("recorded protective order lookup failed: {err}")),
                        false,
                    )
                }
                // `next_lookup` never lets a row with a position be decided
                // before its own off-page stop is looked up; loud if it did.
                None => {
                    return (
                        fail(
                            w,
                            format!(
                                "recorded protective order {id} was neither listed nor looked up"
                            ),
                        ),
                        false,
                    )
                }
            },
        },
    };
    let clear_dead = match plan::sweep_verdict(
        &reads.open_orders,
        position.qty,
        entry_side,
        recorded,
        w.filled_qty,
        tolerance,
    ) {
        plan::SweepVerdict::BrokerHolds => return (Protected::BrokerHolds, false),
        plan::SweepVerdict::Retire(reason) => {
            return retired(retire(deps, w, &ctx.position_symbol, reason).await)
        }
        plan::SweepVerdict::Arm { clear_dead } => clear_dead,
    };
    // One coverage judgement for the rest of the row: the read does not change
    // under it (a mutation below ends the epoch instead).
    let coverage = plan::coverage(&reads.open_orders, entry_side).unwrap_or_default();
    if coverage.dormant > Decimal::ZERO
        && plan::covers(coverage.active + coverage.dormant, position.qty, tolerance)
    {
        // `F-20`: before this fix the dormant leg read as protection and the
        // row was left alone.
        warn!(
            client_order_id = %w.client_order_id,
            instrument_id = %w.instrument_id,
            position_qty = %position.qty,
            active_qty = %coverage.active,
            dormant_qty = %coverage.dormant,
            "a bracket/OTO entry's stop leg is dormant (the entry is still filling, or ended part filled before it activated) and does not protect the position, so this row re-arms what it can"
        );
        metrics::counter!(
            "protective_stop_dormant_leg_discounted_total",
            "instrument_id" => w.instrument_id.clone()
        )
        .increment(1);
    }
    // Never more stop than exposure (#162): capped at what no active stop
    // covers, which for a SHORT is the only cap -- a buy stop reserves no
    // shares, so its `qty_available` never shrinks as stops rest. Less what a
    // still-filling bracket/OTO entry has already filled (`F-20`): its legs
    // activate for the parent's full quantity when it completes. Judged on
    // the read alone, so the changes below cannot move it.
    let uncovered = coverage.uncovered(position.qty, entry_side);
    let qty = plan::arm_qty(
        w.filled_qty,
        position.qty_available,
        coverage.armable(position.qty, entry_side),
    );
    // `F-20`. On a short that cap is only as good as the stops it counts, and
    // one this pass could not resolve may be live: arming beside it could flip
    // the position. Loud, before any change; the next pass looks again.
    if let (false, Some(why)) = (qty.is_zero(), unresolved) {
        return (
            fail(
                w,
                format!("not arming on a short beside a stop that may be live: {why}"),
            ),
            false,
        );
    }

    let mut attempt = w.attempt;
    let mut changed = false;
    if let Some(dead) = clear_dead {
        match db::clear_dead_protection(&deps.pool, &w.client_order_id, &dead).await {
            Ok(Some(new_attempt)) => {
                warn!(
                    client_order_id = %w.client_order_id,
                    instrument_id = %w.instrument_id,
                    dead_protective_order_id = %dead,
                    "recorded protective order is no longer live at the broker; re-arming"
                );
                metrics::counter!("protective_stop_dead_cleared_total").increment(1);
                attempt = new_attempt;
                changed = true;
            }
            // Someone else cleared or replaced it first; the next pass sees
            // their result, and the rows after this one read again.
            Ok(None) => return (Protected::NotSettled, true),
            Err(err) => {
                return (
                    fail(w, format!("clearing a dead protective order failed: {err}")),
                    false,
                )
            }
        }
    }
    // A resting extended-hours EXIT reserves the whole position, so
    // `qty_available` reads 0 and this sweep -- and every sweep after it --
    // cannot re-arm. Reclaim the balance so the next pass can.
    if position.qty_available.is_zero()
        && reclaim_stale_extended_exit(deps, &reads.open_orders, w).await
    {
        changed = true;
    }
    if qty.is_zero() {
        if plan::arm_qty(w.filled_qty, position.qty_available, uncovered).is_zero() {
            nothing_to_protect(w, &ctx.position_symbol);
        } else {
            info!(
                client_order_id = %w.client_order_id,
                instrument_id = %w.instrument_id,
                uncovered_qty = %uncovered,
                pending_fill = %coverage.pending_fill,
                dormant_qty = %coverage.dormant,
                "no protective stop placed: the rest is a still-filling bracket entry's, whose stop leg covers it once the entry completes"
            );
        }
        return (Protected::NotSettled, changed);
    }
    let stop_px = match superseded_at {
        Some(newest) => {
            info!(
                client_order_id = %w.client_order_id,
                instrument_id = %w.instrument_id,
                own_stop_px = %w.stop_px,
                newest_stop_px = %newest,
                %qty,
                "arming a superseded entry's uncovered quantity at the newest entry's stop"
            );
            newest
        }
        None => w.stop_px,
    };
    // A placement attempt changes the broker whatever it returns: an error can
    // arrive after Alpaca accepted the order.
    (
        place_and_record(deps, ctx, w, qty, stop_px, attempt, market).await,
        true,
    )
}

/// A retirement's outcome, and whether it changed the ledger.
fn retired(outcome: Protected) -> (Protected, bool) {
    let changed = outcome == Protected::Retired;
    (outcome, changed)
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
/// while nothing guards it. Returns whether a cancel was ATTEMPTED, which
/// counts as a broker change for the shared read whatever it returned.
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
) -> bool {
    let Some(order_id) = plan::stale_extended_exit(
        live_orders,
        side_str(w.side),
        common::time::now_unix_ns(),
        plan::extended_exit_max_age_ns(),
    ) else {
        return false;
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
    true
}

/// How long the fill trigger waits for a close or sweep placement on the same
/// instrument before handing the position to the sweep.
const DEFAULT_FILL_PROTECTION_LOCK_WAIT_MS: u64 = 5_000;

/// The fill trigger's placement: runs once, the instant an entry fills.
async fn protect_filled(deps: &ProtectDeps, w: &db::Wanted) -> Protected {
    let status = Status::try_from(w.status).unwrap_or(Status::Unspecified);
    if !plan::should_protect(status, w.filled_qty) {
        return Protected::NotSettled;
    }

    // An ATTACHED bracket is already resting the instant the entry fills, so
    // the fill trigger has nothing to do — placing here would put a second stop
    // on top of the bracket's own leg and sell the position twice on the way
    // down. Only the sweep re-examines an attached row, and only because the
    // broker can stop holding those legs (`close_position` cancels them).
    //
    // `F-26`: not when the entry ended part filled. Alpaca cancels a
    // bracket's legs with its parent, so its filled shares have nothing
    // resting; on paper the sweep found them 24.6 s later. Run the sweep's
    // own judgement on the instrument now: it reads the broker, so legs that
    // did survive still count and nothing is doubled.
    if w.shape == ProtectionShape::Attached {
        if plan::attached_entry_ended_part_filled(status, w.filled_qty) {
            return sweep_for_part_filled_entry(deps, w).await;
        }
        return Protected::NotSettled;
    }

    // Past this line the position is live and unprotected, so every remaining
    // exit is a loud `Failed` that keeps the row flagged -- never a quiet
    // "nothing to do", which would retire the sweep's only record of it.
    let ctx = match instrument_ctx(deps, &w.instrument_id) {
        Ok(ctx) => ctx,
        Err(reason) => return fail(w, reason),
    };

    // #79. Held from the broker read through the placement and its record, and
    // taken by `close_position` and the panic path across their cancel and
    // close. Without it a reader could lose the race to a close that fills and
    // then rest a stop on a flat account. The fill trigger waits briefly,
    // because it runs once and skipping would leave a fresh position unguarded
    // until the next sweep.
    // #165. Read before the lock, like the sweep: nothing it costs lengthens the
    // hold a close or panic waits on.
    let market = market_view(deps, &ctx, &w.instrument_id).await;
    let lock = db::lock_instrument(
        &deps.pool,
        &w.instrument_id,
        std::time::Duration::from_millis(common::config::env_parse(
            "FILL_PROTECTION_LOCK_WAIT_MS",
            DEFAULT_FILL_PROTECTION_LOCK_WAIT_MS,
        )),
    )
    .await;
    let _instrument_lock = match lock {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            return fail(
                w,
                "instrument lock busy past the fill-trigger wait; the sweep will retry".to_string(),
            )
        }
        Err(err) => return fail(w, format!("instrument lock failed: {err}")),
    };

    // Size against BROKER truth, not our ledger. Alpaca fee-shaves a crypto
    // buy, so a stop for the full filled quantity is rejected outright and the
    // position stays unprotected -- measured live on 2026-08-04, and the same
    // rule LESSONS already carries for the close path.
    let position = match deps.client.position_snapshot(&ctx.position_symbol).await {
        Ok(p) => p,
        Err(err) => return fail(w, format!("position lookup failed: {err}")),
    };
    let Some(position) = position else {
        nothing_to_protect(w, &ctx.position_symbol);
        return Protected::NotSettled;
    };
    // F-18. A post-fill row is protected as an ENTRY, on the opposite side,
    // so a SELL that only reduced a long (every crypto sell) would get a BUY
    // "stop" that rebuys what was sold. The sweep retires such a row for the
    // same reason (`plan::sweep_verdict`); the fill trigger must not place
    // first. Not a failure: there is no exposure this entry opened.
    if plan::opposite_side(position.qty, plan::side_str(w.side)) {
        warn!(
            client_order_id = %w.client_order_id,
            instrument_id = %w.instrument_id,
            position_qty = %position.qty,
            entry_side = plan::side_str(w.side),
            "post-fill protection skipped: the broker position is on the opposite side of this entry, so a protective order would add to it"
        );
        return Protected::NotSettled;
    }
    let qty = plan::protective_qty(w.filled_qty, position.qty_available);
    if qty.is_zero() {
        nothing_to_protect(w, &ctx.position_symbol);
        return Protected::NotSettled;
    }
    // No uncovered-exposure cap here, unlike the sweep (#162), and no orders
    // read to compute one. The fill trigger places only `PostFill` rows. Most
    // are crypto buys: a crypto position cannot be short, and a resting sell
    // stop reserves the balance, so `qty_available` already excludes every
    // quantity a live stop covers. Equity `PostFill` rows reach here too (a
    // bot's out-of-hours entry, an operator's post-fill stop from the ticket):
    // a long's sell stop reserves its quantity the same way, but an equity
    // SHORT's buy-to-close stop is placed without the sweep's cap, so two
    // short entries on one symbol can each place a stop sized to their own
    // fill. Bounded by `protective_qty` (never more than this entry filled).
    place_and_record(deps, &ctx, w, qty, w.stop_px, w.attempt, &market).await
}

/// How long the fill trigger waits for the broker's order list to show an
/// order the trade stream has already reported ended (`F-26`). On paper the
/// list was still behind 0.9 s after the stream.
const DEFAULT_LIST_CATCH_UP_MS: u64 = 5_000;

/// Between two reads of the order list while it catches up.
const LIST_CATCH_UP_POLL: std::time::Duration = std::time::Duration::from_millis(500);

/// `F-26`. Wait, within `FILL_PROTECTION_LIST_CATCH_UP_MS`, until the broker's
/// order list stops showing `ended` as live ([`plan::listed_live`]). The sweep
/// judges coverage from that list; judged while the list still shows the
/// order working, a position is left to legs that are gone.
///
/// Never an error: an order missing from the page, a failed read or the
/// bound running out only stops the wait. The sweep then judges what it
/// reads, and the periodic pass checks again.
async fn await_list_catch_up(deps: &ProtectDeps, instrument_id: &str, ended: &str) {
    let Ok(ctx) = instrument_ctx(deps, instrument_id) else {
        return;
    };
    let bound = std::time::Duration::from_millis(common::config::env_parse(
        "FILL_PROTECTION_LIST_CATCH_UP_MS",
        DEFAULT_LIST_CATCH_UP_MS,
    ));
    let started = tokio::time::Instant::now();
    loop {
        match deps.client.list_live_orders_for_symbol(&ctx.symbol).await {
            Ok(page) if plan::listed_live(&page, ended) == Some(true) => {}
            Ok(_) => return,
            Err(err) => {
                warn!(
                    client_order_id = %ended,
                    error = %err,
                    "order list read failed while waiting for it to show the order ended; sweeping on what the sweep reads"
                );
                return;
            }
        }
        if started.elapsed() >= bound {
            warn!(
                client_order_id = %ended,
                instrument_id = %instrument_id,
                waited_ms = started.elapsed().as_millis() as u64,
                "the broker's order list still shows an order the stream reported ended; sweeping anyway, and the periodic pass checks again"
            );
            metrics::counter!("protective_stop_list_lag_unresolved_total").increment(1);
            return;
        }
        tokio::time::sleep(LIST_CATCH_UP_POLL).await;
    }
}

/// One sweep pass over `instrument_id`, run now by the fill trigger once the
/// order list shows `ended` ended, and each row's outcome. The same judgement
/// as the periodic sweep ([`sweep_instrument`]): the broker's orders and
/// position under the instrument lock, every row on the instrument judged
/// together. A busy lock or a failed read leaves the rows to the next
/// periodic pass, as there. `Ok(None)`: nothing on it wants protection.
async fn sweep_now(
    deps: &ProtectDeps,
    instrument_id: &str,
    ended: &str,
) -> Result<Option<Vec<(String, Protected)>>, sqlx::Error> {
    let Some(group) =
        db::sweep_group(&deps.pool, instrument_id, db::SWEEP_ROWS_PER_INSTRUMENT).await?
    else {
        return Ok(None);
    };
    await_list_catch_up(deps, instrument_id, ended).await;
    let (results, _uncovered) = sweep_instrument(deps, &group).await;
    let mut outcomes = Vec::with_capacity(results.len());
    let mut decided = Vec::new();
    for (row, (outcome, done)) in group.rows.iter().zip(results) {
        if done {
            decided.push(row.clone());
        }
        outcomes.push((row.client_order_id.clone(), outcome));
    }
    if let Err(err) = db::mark_swept(&deps.pool, &decided).await {
        warn!(
            instrument_id = %instrument_id,
            error = %err,
            "could not record the sweep rotation; this instrument may lead the next pass again"
        );
    }
    Ok(Some(outcomes))
}

/// `F-26`: an ATTACHED entry that ended part filled. Its own outcome from
/// [`sweep_now`].
async fn sweep_for_part_filled_entry(deps: &ProtectDeps, w: &db::Wanted) -> Protected {
    info!(
        client_order_id = %w.client_order_id,
        instrument_id = %w.instrument_id,
        filled_qty = %w.filled_qty,
        "a bracket entry ended part filled, so its legs may be gone; sweeping its instrument now"
    );
    match sweep_now(deps, &w.instrument_id, &w.client_order_id).await {
        Ok(Some(outcomes)) => outcomes
            .into_iter()
            .find(|(id, _)| *id == w.client_order_id)
            .map_or(Protected::NotSettled, |(_, outcome)| outcome),
        Ok(None) => Protected::NotSettled,
        Err(err) => fail(w, format!("sweep read failed: {err}")),
    }
}

/// `F-37`. An order with no protection row of its own ended: cancelled or
/// expired. A bracket's legs are such orders (the broker mints their ids), and
/// a cancel that loses the race to its entry's last fill lets the entry
/// complete and then takes the legs (paper, 2026-10-15: 1.1 s after the
/// fill, three times in five). The entry's own fill trigger had already
/// trusted them. So when such an order ends on an instrument where something
/// wants protection, sweep it now rather than on the next pass.
///
/// Placing nothing it would not: the sweep reads the broker, and a position
/// still guarded reads covered. The outcome is the first placement among the
/// instrument's rows, else `NotSettled`.
async fn protect_after_order_ended(deps: &ProtectDeps, order_id: &str) -> Protected {
    let (instrument_id, status) = match db::order_brief(&deps.pool, order_id).await {
        Ok(Some(brief)) => brief,
        Ok(None) => return Protected::NotSettled,
        Err(err) => {
            warn!(client_order_id = %order_id, error = %err, "order lookup failed after it ended; the sweep checks its instrument on its next pass");
            return Protected::NotSettled;
        }
    };
    let status = Status::try_from(i32::from(status)).unwrap_or(Status::Unspecified);
    if !plan::ended_unfilled(status) {
        return Protected::NotSettled;
    }
    info!(
        client_order_id = %order_id,
        instrument_id = %instrument_id,
        status = ?status,
        "an order ended on an instrument that may want protection; sweeping it now"
    );
    match sweep_now(deps, &instrument_id, order_id).await {
        Ok(Some(outcomes)) => outcomes
            .into_iter()
            .map(|(_, outcome)| outcome)
            .find(|o| matches!(o, Protected::Placed(_)))
            .unwrap_or(Protected::NotSettled),
        Ok(None) => Protected::NotSettled,
        Err(err) => {
            warn!(instrument_id = %instrument_id, error = %err, "sweep read failed after an order ended; the periodic pass checks again");
            Protected::NotSettled
        }
    }
}

/// The broker holds nothing to protect: the position closed between the fill
/// and now. Not a failure -- there is no exposure to guard. The row stays
/// flagged and the next sweep re-checks, which is cheap and self-resolving if
/// this was a momentary view of a settling position.
///
/// LOGGED, not silent. A zero here is also what a wrong `position_symbol`
/// produces (a 404 maps to zero), and when that happened on 2026-08-04 the
/// sweep went completely quiet over a live unprotected position --
/// indistinguishable from having no work to do. One line makes the two cases
/// tell apart.
fn nothing_to_protect(w: &db::Wanted, position_symbol: &str) {
    info!(
        client_order_id = %w.client_order_id,
        position_symbol = %position_symbol,
        filled_qty = %w.filled_qty,
        "no protective stop placed: broker reports nothing available to protect"
    );
    metrics::counter!("protective_stop_nothing_to_protect_total").increment(1);
}

/// Place a protective stop for `qty` at `stop_px` on `w`'s key `attempt`, then
/// record it against `w`. Place first, record second (see the module docs).
///
/// The key and the record are always the ROW's own, even when `stop_px` is a
/// newer entry's level (#162): each row keeps sole ownership of one stop sized
/// within its own fill, so the attempt numbering and the "its stop filled, the
/// trade is over" check stay per row.
async fn place_and_record(
    deps: &ProtectDeps,
    ctx: &InstrumentCtx,
    w: &db::Wanted,
    qty: Decimal,
    stop_px: Decimal,
    attempt: i32,
    market: &MarketView,
) -> Protected {
    let Some(stop) = plan::plan(
        plan::side_str(w.side),
        qty,
        stop_px,
        plan::slip_bps_from_env(),
    ) else {
        return fail(w, "no plannable stop (unrecognized entry side)".to_string());
    };

    let key = plan::protective_client_order_id(&w.client_order_id, attempt);
    let (body, closing) = match protective_order(ctx, w, &stop, &key, market).await {
        Ok(order) => order,
        Err(deferred) => return deferred,
    };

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
                _ => return classify_place_failure(deps, ctx, w, &err).await,
            }
        }
    };

    match db::record_placed(&deps.pool, &w.client_order_id, &broker_order_id).await {
        Ok(true) if closing => {
            warn!(
                client_order_id = %w.client_order_id,
                instrument_id = %w.instrument_id,
                side = %stop.side,
                qty = %stop.qty,
                stop_price = %stop.stop_price,
                broker_order_id = %broker_order_id,
                "protective stop level already through the market: closed the protected quantity instead"
            );
            Protected::Placed(broker_order_id)
        }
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

/// What the market looks like for one instrument, read BEFORE the instrument
/// lock is taken (#165).
///
/// Neither half is broker state the lock guards (#79): a quote is an
/// observation, and the session is the venue's clock. Reading them outside the
/// lock keeps every paced call they may cost out of the hold that panic and
/// flatten-all wait on (see [`DEFAULT_SWEEP_LOCK_EPOCH_MS`]). Staleness is
/// judged at DECISION time against the quote's own timestamp, so a view read a
/// little earlier can only age into "unchecked", never into a wrong verdict.
pub(crate) struct MarketView {
    touch: Option<crate::risk::context::Touch>,
    /// Only read for equities; crypto trades around the clock.
    phase: Option<common::session::UsSessionPhase>,
}

/// Read the [`MarketView`] for an instrument.
///
/// The quote is the order path's pair -- the gateway's last-value cache and the
/// broker's REST latest quote, whichever is fresher
/// (`submit::quote_cache::freshest`) -- except that a cache entry already within
/// `SUBMIT_MAX_QUOTE_AGE_NS` is used without the REST call. That call is paced
/// and shared with bots and closes, and Alpaca's REST crypto quote was measured
/// 11-41s old against the cache's sub-second one: it could only replace a fresh
/// cache entry with an older book. Every failure degrades to `None`.
async fn market_view(deps: &ProtectDeps, ctx: &InstrumentCtx, instrument_id: &str) -> MarketView {
    let cached = match &deps.quote_cache {
        Some(conn) => crate::submit::quote_cache::read(conn, instrument_id).await,
        None => None,
    };
    let now_ns = common::time::now_unix_ns();
    let cache_is_fresh = cached.as_ref().is_some_and(|t| {
        t.ts_ns <= now_ns && now_ns - t.ts_ns <= plan::max_quote_age_ns_from_env()
    });
    let touch = if cache_is_fresh {
        cached
    } else {
        let rest = match deps.client.latest_quote(&ctx.symbol, ctx.asset_class).await {
            Ok(touch) => touch,
            Err(err) => {
                warn!(instrument_id, error = %err, "protective stop: latest quote failed");
                None
            }
        };
        crate::submit::quote_cache::freshest(rest, cached)
    };
    let phase = match ctx.asset_class {
        AssetClass::Crypto => None,
        AssetClass::UsEquity => Some(
            deps.client
                .us_session_phase_or_fixed(common::time::now_unix_ns())
                .await,
        ),
    };
    MarketView { touch, phase }
}

/// The order that protects `stop` -- the stop itself, or, when its level is
/// already through the market, the close it stands for (#165). The `bool` is
/// whether it is a close. `Err` carries the outcome when nothing may be sent.
///
/// A through stop is never placed: Alpaca elects it at once and it rests as a
/// limit above (or below) the market, reserving the balance while reading as
/// protection (see [`plan::Marketability`]). A level through by more than the
/// sanity band ([`plan::ThroughBand`]) is not closed either: it is refused,
/// loudly, every pass. A missing or stale quote is NOT evidence either way, so
/// the stop is placed exactly as before and the gap is counted.
async fn protective_order(
    ctx: &InstrumentCtx,
    w: &db::Wanted,
    stop: &plan::ProtectiveStop,
    key: &str,
    market: &MarketView,
) -> Result<(alpaca_rs_client::trading::requests::OrderRequest, bool), Protected> {
    // Read now, AFTER the view was fetched: a clock read before the fetch makes
    // a quote stamped during it look future-dated, and so unusable.
    let now_ns = common::time::now_unix_ns();
    let verdict = plan::stop_marketability(
        plan::side_str(w.side),
        stop.stop_price,
        market.touch.clone(),
        now_ns,
        plan::max_quote_age_ns_from_env(),
        plan::through_band_from_env(ctx.asset_class),
    );
    match verdict {
        plan::Marketability::NotThrough => {}
        plan::Marketability::Unchecked(reason) => {
            info!(
                client_order_id = %w.client_order_id,
                instrument_id = %w.instrument_id,
                reason = reason.label(),
                "protective stop level not checked against the market; placing it unchecked"
            );
            metrics::counter!("protective_stop_marketability_unchecked_total", "reason" => reason.label())
                .increment(1);
        }
        plan::Marketability::Through {
            by,
            limit,
            within_band,
        } => {
            let action = plan::through_action(ctx.asset_class, market.phase, within_band);
            metrics::counter!("protective_stop_through_market_total", "action" => action.label())
                .increment(1);
            let (bid, ask) = market
                .touch
                .as_ref()
                .map(|t| (t.bid.to_string(), t.ask.to_string()))
                .unwrap_or_default();
            match action {
                plan::ThroughAction::Close => {
                    let body = plan::to_alpaca_close_body(stop, &ctx.symbol, key, ctx.asset_class);
                    return Ok((body, true));
                }
                plan::ThroughAction::RefuseFarThrough => {
                    warn!(
                        client_order_id = %w.client_order_id,
                        instrument_id = %w.instrument_id,
                        stop_price = %stop.stop_price,
                        bid = %bid,
                        ask = %ask,
                        through_by = %by,
                        band = %limit,
                        "protective stop level is FAR through the market: refusing to place it or to \
                         close the position on it; check the level"
                    );
                    return Err(fail(
                        w,
                        format!(
                            "protective stop level {} is {by} through the market (bid {bid}, ask \
                             {ask}), past the {limit} sanity band: neither placed nor closed",
                            stop.stop_price
                        ),
                    ));
                }
                plan::ThroughAction::Defer => {
                    return Err(fail(
                        w,
                        format!(
                            "protective stop level {} is already through the market (bid {bid}, \
                             ask {ask}) outside the regular session; the position will be closed \
                             once it opens",
                            stop.stop_price
                        ),
                    ));
                }
            }
        }
    }
    Ok((
        plan::to_alpaca_body(stop, &ctx.symbol, key, ctx.asset_class),
        false,
    ))
}

/// Decide whether a refused placement is an unprotected position or a balance
/// already committed to something else (#168).
///
/// **Asks the broker, never the error text.** Alpaca's own words for this are a
/// `403` with code `40310000`, but this module's standing rule -- stated at
/// `submit/alpaca.rs:27-33` and already followed by the duplicate-key recovery
/// just above -- is that an ambiguous vendor failure is resolved by re-reading
/// broker state rather than by pattern-matching text we do not control. So: one
/// extra read, only on a path that has already failed.
///
/// `qty_available == 0` with a position still held means something else holds
/// the balance -- a close in flight, or a resting order. That is not a position
/// without protection, and it must not be reported as one.
///
/// Every other shape, INCLUDING a read that itself fails, is a `fail`: an
/// unreadable broker is not evidence the position is fine, which is the same
/// posture `ensure_protected` takes on an unreadable ledger.
async fn classify_place_failure(
    deps: &ProtectDeps,
    ctx: &InstrumentCtx,
    w: &db::Wanted,
    err: &crate::submit::alpaca::VendorError,
) -> Protected {
    match deps
        .client
        .position_qty_available(&ctx.position_symbol)
        .await
    {
        Ok(available) if available.is_zero() => blocked(w, format!("place_order failed: {err}")),
        _ => fail(w, format!("place_order failed: {err}")),
    }
}

/// Wanted, refused, and not an alarm. INFO, its own counter, and the row stays
/// flagged so the next sweep retries -- see [`Protected::Blocked`].
fn blocked(w: &db::Wanted, reason: String) -> Protected {
    info!(
        client_order_id = %w.client_order_id,
        instrument_id = %w.instrument_id,
        filled_qty = %w.filled_qty,
        stop_px = %w.stop_px,
        reason = %reason,
        "protective stop not placed: the position's balance is committed elsewhere (a close in flight, or a resting order). Retrying next sweep"
    );
    metrics::counter!("protective_stop_blocked_total").increment(1);
    Protected::Blocked(reason)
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
