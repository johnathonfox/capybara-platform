//! The panic sweep: per-instrument **cancel-then-close**, sequenced.
//!
//! # Why this is not cancel-all followed by flatten-all
//!
//! It used to be. `panic_handler` called `cancel::cancel_all` — Alpaca's
//! account-wide `DELETE /v2/orders` — and then `flatten::flatten_all`. The
//! account-wide cancel kills **every** open order, including the broker-held
//! bracket/OCO legs that are the only protection every bot position has
//! (CLAUDE.md principle #6: never in-memory "mental stops"). `flatten_all` then
//! walked instruments sequentially, so **between those two calls every position
//! in the account was naked for the entire duration of the flatten** — and if
//! the flatten partially failed, those positions stayed naked while the
//! endpoint answered 200.
//!
//! Sequencing per instrument shrinks the exposure from "every position, for the
//! whole flatten" to "one position, for one round trip", and a failure on one
//! instrument leaves all the others still protected.
//!
//! # Cancel first, within an instrument
//!
//! Never the reverse. A resting protective stop-sell and a fresh market-sell
//! for the same position can **both** fill: the flatten takes the position to
//! zero and the stop then sells again, into a short. Cancelling first also
//! releases held quantity, so `flatten_one`'s `position_qty_available` read is
//! not depressed by the very order we are about to remove.
//!
//! # One order path
//!
//! The close is still `flatten::flatten_one`, which routes an emergency market
//! order through D's write-ahead → risk → paced-Alpaca path (CLAUDE.md
//! principle #2). Alpaca's `DELETE /v2/positions?cancel_orders=true` would do
//! all of this atomically broker-side and is **deliberately not used**: it
//! bypasses OMS and risk entirely and leaves the ledger blind to closes it
//! never saw.
//!
//! # Cost
//!
//! Every broker call here shares one paced `TradingClient`/`RateGate` (paper is
//! roughly 200 req/min). Per instrument this sweep costs one open-orders list,
//! N cancels, one position read, and one place — where the old path cost one
//! account-wide DELETE for the whole book. A panic across many instruments
//! therefore takes meaningfully longer. That is the correct trade, and the
//! `info` lines below exist so an operator watching a spinner can see it
//! working.
//!
//! # A close reporting success is not proof the position is flat
//!
//! `flatten_one`'s `Ok` means an order was submitted, not that the full
//! position was closed. `close::closeable_side_qty` clamps a long's sell to
//! `min(ledger, available)`, and Alpaca's cancel is accepted at `204` but
//! releases held quantity through `pending_cancel` **asynchronously** — the
//! assumption that the release is effectively synchronous with the cancel
//! response is unverified and, under load, false. So a cancel that just
//! fired can leave `qty_available` well under the ledger, `flatten_one`
//! sells only what is available, answers `Ok`, and the remainder sits with
//! no stop and no mention anywhere unless something compares what was
//! submitted against what was owed. [`close_shortfall_message`] is that
//! comparison — see `submit::close::partial_close_shortfall` for the dust
//! tolerance that keeps a legitimate fee-shave (LESSONS) from being reported
//! as a false shortfall.
//!
//! # Post-sweep mop-up
//!
//! `panic_all` enumerates `db::net_positions`, so an instrument with a
//! **zero** net position is never touched by the per-instrument loop above —
//! including a resting, unfilled entry limit on it. Left alone, that order
//! can fill seconds after a "successful" panic and open a brand-new
//! position with no bracket ever placed. After the per-instrument sweep
//! completes, `panic_all` therefore also runs [`mop_up`] to catch exactly
//! that.
//!
//! This is safe in that position ONLY: after the sweep, never before. Read
//! the call site's comment before touching the order.
//!
//! **This is no longer `cancel::cancel_all`** (the account-wide `DELETE
//! /v2/orders`). That endpoint cancels *everything* open, indiscriminately,
//! and a prior version of this sweep used exactly that — which turned out to
//! reopen the branch's own invariant two different ways:
//!
//! - **It could cancel the sweep's own just-submitted closes.** An equity
//!   close is `market`/`day`, and `is_emergency` skips the marketability/
//!   clock gate — so a panic hit outside regular hours or during a halt can
//!   leave that close `queued`-but-open at Alpaca right up until the mop-up
//!   runs. An unfiltered account-wide cancel kills that close along with
//!   everything else: protection cancelled, the close meant to replace it
//!   also cancelled, position still open, and the report still says
//!   `flattened` with `unprotected: []`.
//! - **It could strip protection from a position the ledger never knew
//!   about.** `db::net_positions` is a ledger snapshot; an entry that filled
//!   just before or during the sweep, ahead of reconcile, has a REAL broker
//!   position with live bracket legs that the per-instrument loop never
//!   enumerated and never attempted to close — an unfiltered cancel strips
//!   that protection silently, with no entry in `unprotected` anywhere.
//!
//! [`mop_up`] instead lists open orders first and cancels only the
//! complement of two exclusion sets built from real data gathered right
//! before it runs: the sweep's own submitted broker order ids
//! (`report.flattened`), and the venue symbols of any broker position the
//! ledger never enumerated at all (from a broker-truth positions read —
//! see [`broker_positions_resolved`] and [`unenumerated_broker_positions`]).
//! That broker-truth read is also what makes those unenumerated positions
//! reportable: [`apply_unenumerated_positions`] files each one under
//! `unprotected`, unconditionally, whether or not the exclusion above
//! managed to keep its orders un-cancelled — the reporting is the
//! non-negotiable half of this fix, the exclusion is best-effort on top of
//! it.
//!
//! That single broker-truth read is itself a TOCTOU window (Minor Finding
//! 2): it is taken once, before the mop-up runs, so a position that fills
//! *after* it — during the mop-up's own paced list-then-cancel — is neither
//! excluded from that cancel nor reported. `panic_all` closes this by taking
//! a SECOND broker-truth read after the mop-up completes and folding it
//! through the same [`apply_unenumerated_positions`]. That second read can
//! no longer shield anything (the mop-up already ran), but it still reports
//! it, which is the half of this fix that actually matters.

use contracts::registry::AssetClass;
use rust_decimal::Decimal;
use std::collections::HashSet;
use std::str::FromStr;

use crate::submit::alpaca::VendorError;
use crate::submit::cancel_scope::{self, CancelTally};
use crate::submit::close;
use crate::submit::{db, SubmitState};

use super::cancel;
use super::flatten::{self, ErrorItem, FlattenedItem};
use super::panic_guard::PANIC_GUARD_ASSUMED_MAX_INSTRUMENTS;
use super::panic_report::{fold_panic, InstrumentPanic, PanicReport};

/// The report for a sweep that never started because the ledger could not be
/// read. Pure. An empty [`PanicReport`] would serialize as a clean success and
/// tell the operator every position is fine, which is the one thing we do not
/// know.
pub(crate) fn enumeration_failure(error: String) -> PanicReport {
    PanicReport {
        errors: vec![ErrorItem {
            scope: "flatten".to_string(),
            instrument_id: None,
            error,
        }],
        ..Default::default()
    }
}

/// The report for when the sweep's spawned task did not run to completion --
/// it panicked, or the runtime dropped it -- so its `JoinHandle` resolved to
/// an `Err` instead of a [`PanicReport`].
///
/// This is a different situation from [`enumeration_failure`], which fires
/// when the sweep never started: here the sweep may have gotten partway
/// through cancelling and closing positions before it was lost, so unlike
/// every other error path in this module there is no per-instrument
/// information to report at all -- not even which instruments were touched.
/// `unprotected` is deliberately left empty rather than guessed at
/// (fabricating instrument ids here would be worse than omitting them), and
/// the message says so explicitly rather than reading like an ordinary
/// enumeration failure, so an operator does not mistake "we don't know" for
/// "nothing happened". `scope` is `"panic_task"`, distinct from every
/// per-instrument `"cancel"`/`"flatten"` scope, so this is never confused
/// with a single instrument's failure.
pub(crate) fn task_lost(join_error: String) -> PanicReport {
    PanicReport {
        errors: vec![ErrorItem {
            scope: "panic_task".to_string(),
            instrument_id: None,
            error: format!(
                "panic sweep task did not complete ({join_error}); its outcome is \
                 UNKNOWN, not clean -- it may have cancelled protective orders on \
                 some positions and not closed them before it was lost. Check open \
                 positions and orders on the broker directly; do not assume any \
                 position is still protected until you have."
            ),
        }],
        ..Default::default()
    }
}

/// Whether the book size the sweep just enumerated exceeds
/// [`PANIC_GUARD_ASSUMED_MAX_INSTRUMENTS`], the ceiling
/// `panic_guard::PANIC_GUARD_TTL_NS` was derived assuming (Finding D). Pure,
/// so this decision is unit-tested independently of `panic_all` (which
/// cannot be — no broker fake).
fn book_exceeds_ttl_assumption(total: usize) -> bool {
    total > PANIC_GUARD_ASSUMED_MAX_INSTRUMENTS
}

/// The partial-cancel rule: any individual cancel failure on `symbol` is an
/// error, worded against the tally's own counts. Pure and separated from
/// [`scoped_cancel`] specifically so this decision is unit-tested rather than
/// living only inside a broker-bound `async fn`.
fn cancel_error_message(tally: CancelTally, symbol: &str) -> Option<String> {
    (tally.failed > 0).then(|| {
        format!(
            "{} of {} scoped cancels failed on {symbol}",
            tally.failed,
            tally.canceled + tally.failed
        )
    })
}

/// Cancel ONE instrument's resting broker orders.
///
/// Returns the ids actually cancelled plus an optional error. Both, not one or
/// the other: a partial cancel must still report the ids it killed, or the
/// audit row under-reports real cancellations.
///
/// The symbol comes from [`cancel_scope::cancel_scope_symbol`] — the
/// **slashed** submission-time symbol (`BTC/USD`), never the slashless
/// `order_stream_symbol` (`BTCUSD`) that `position_lookup_symbol` returns for
/// the position read a few lines later in `flatten_one`. Issued against the
/// wrong one this cancels nothing and reports success; read
/// `submit::cancel_scope`'s module doc before touching this.
async fn scoped_cancel(st: &SubmitState, instrument_id: &str) -> (Vec<String>, Option<String>) {
    let Some(inst) = st.registry.get(instrument_id) else {
        return (
            Vec::new(),
            Some(format!("unknown instrument {instrument_id}")),
        );
    };
    let Some(alpaca_venue) = inst.venues.get("alpaca") else {
        return (
            Vec::new(),
            Some(format!("no alpaca venue for {instrument_id}")),
        );
    };
    let symbol = cancel_scope::cancel_scope_symbol(alpaca_venue);
    match cancel_scope::cancel_open_orders_for_symbol(&st.client, &symbol, instrument_id).await {
        Ok((tally, ids)) => {
            let error = cancel_error_message(tally, &symbol);
            (ids, error)
        }
        Err(e) => (
            Vec::new(),
            Some(format!("list_open_orders_for_symbol: {e}")),
        ),
    }
}

/// Whether a successful close left a material shortfall against the full
/// `net_qty` the sweep intended to close — see `submit::close::
/// partial_close_shortfall` for the dust-tolerance rule. `None` when there
/// is no material gap; a close that failed outright is handled entirely by
/// the `close: Err` arm of `InstrumentPanic` and never reaches this
/// function (see [`panic_one`]).
///
/// The parse of `item.qty` can only fail if `flatten_one`'s own
/// `Decimal::to_string()` output somehow fails to round-trip — unreachable
/// in practice, since it is never vendor or model data (LESSONS: never
/// trust a stated number, but this is not one). Rather than silently trust
/// an unconfirmed close in that case, this reports a shortfall anyway: the
/// invariant is "never claim protected without proof," not "assume the
/// happy path."
fn close_shortfall_message(
    net_qty: Decimal,
    item: &FlattenedItem,
    asset_class: AssetClass,
) -> Option<String> {
    let target_qty = net_qty.abs();
    let submitted_qty = match Decimal::from_str(&item.qty) {
        Ok(q) => q,
        Err(e) => {
            return Some(format!(
                "close reported qty {:?} which failed to parse as a decimal ({e}) \
                 -- treating as an unconfirmed close",
                item.qty
            ));
        }
    };
    let gap = close::partial_close_shortfall(target_qty, submitted_qty, asset_class)?;
    Some(format!(
        "close submitted only {submitted_qty} of {target_qty} (short {gap}) -- the \
         remainder is still open with no broker-held stop"
    ))
}

/// Cancel this instrument's protection, then immediately close it. The two
/// steps are adjacent on purpose — this ordering is the whole fix.
async fn panic_one(st: &SubmitState, instrument_id: &str, net_qty: Decimal) -> InstrumentPanic {
    let (canceled_order_ids, cancel_error) = scoped_cancel(st, instrument_id).await;
    let close = flatten::flatten_one(st, instrument_id, net_qty).await;
    let close_shortfall = match &close {
        Ok(item) => {
            // A successful close means flatten_one resolved this instrument
            // in the registry (it errors otherwise), so this lookup should
            // always hit -- but if it somehow doesn't, default to UsEquity's
            // ZERO tolerance rather than Crypto's, so an unresolvable asset
            // class fails toward reporting a shortfall, never toward hiding
            // one.
            let asset_class = st
                .registry
                .get(instrument_id)
                .map(|inst| inst.asset_class)
                .unwrap_or(AssetClass::UsEquity);
            close_shortfall_message(net_qty, item, asset_class)
        }
        Err(_) => None,
    };
    InstrumentPanic {
        instrument_id: instrument_id.to_string(),
        canceled_order_ids,
        cancel_error,
        close,
        close_shortfall,
    }
}

/// One broker position, resolved against our registry where possible.
///
/// `instrument_id` is `format!("unresolved:{symbol}")` when
/// `Registry::resolve` can't place the broker's symbol — an unresolvable
/// position is still carried through and reported (Finding C), never
/// silently dropped, because an unreported naked position is exactly the
/// failure this whole branch exists to prevent.
struct ResolvedBrokerPosition {
    instrument_id: String,
    qty: Decimal,
}

/// Ask the BROKER (not the ledger) what positions are actually open, and
/// resolve each to our instrument id. This is the Finding C data source:
/// `db::net_positions`' ledger snapshot can be stale by the time the sweep
/// finishes, but this call reflects broker truth at the moment it runs.
///
/// A vendor `qty` that fails to parse is treated as non-zero (`Decimal::ONE`)
/// rather than dropped or zeroed — an unparseable quantity is not proof of
/// "no position," and this check exists to catch exactly the positions we
/// are otherwise unsure about, so it must fail toward reporting, not toward
/// silence (mirrors `close_shortfall_message`'s "never trust an unconfirmed
/// number" stance).
async fn broker_positions_resolved(
    st: &SubmitState,
) -> Result<Vec<ResolvedBrokerPosition>, String> {
    let positions = st
        .client
        .list_positions()
        .await
        .map_err(|e: VendorError| format!("list_positions: {e}"))?;
    Ok(positions
        .into_iter()
        .map(|p| {
            let qty = Decimal::from_str(&p.qty).unwrap_or(Decimal::ONE);
            let instrument_id = st
                .registry
                .resolve("alpaca", &p.symbol)
                .map(str::to_string)
                .unwrap_or_else(|| format!("unresolved:{}", p.symbol));
            ResolvedBrokerPosition { instrument_id, qty }
        })
        .collect())
}

/// Which resolved broker positions the ledger-driven per-instrument loop
/// never enumerated at all — Finding C. `enumerated` is every instrument id
/// `db::net_positions` returned at the very top of the sweep, regardless of
/// what happened to it since (an instrument the loop DID enumerate is
/// already fully accounted for in `report`, success or failure, and must not
/// be duplicated here).
///
/// A zero-qty broker position is excluded — nothing to protect. Pure: no I/O.
fn unenumerated_broker_positions(
    broker_positions: &[ResolvedBrokerPosition],
    enumerated: &HashSet<String>,
) -> Vec<String> {
    broker_positions
        .iter()
        .filter(|p| p.qty != Decimal::ZERO && !enumerated.contains(&p.instrument_id))
        .map(|p| p.instrument_id.clone())
        .collect()
}

/// Fold every unenumerated broker position into the report as `unprotected`,
/// each under its own `broker_unreconciled`-scoped error naming it — mirrors
/// how `fold_panic` reports every other unprotected reason, so an operator
/// reading `errors` always finds a reason next to every id in `unprotected`.
/// Guards against double-push the same way `fold_panic` does. Pure.
fn apply_unenumerated_positions(report: &mut PanicReport, ids: Vec<String>) {
    for id in ids {
        report.errors.push(ErrorItem {
            scope: "broker_unreconciled".to_string(),
            instrument_id: Some(id.clone()),
            error: format!(
                "broker reports an open position in {id} that the ledger-driven \
                 sweep never enumerated -- most likely filled during or just \
                 before the sweep and not yet reconciled. No close was \
                 attempted for it; check whether its protective orders are \
                 still resting and close it manually if not."
            ),
        });
        if !report.unprotected.contains(&id) {
            report.unprotected.push(id);
        }
    }
}

/// The error entry for when the broker-truth check itself couldn't run.
/// Distinct from [`apply_unenumerated_positions`]'s per-instrument errors:
/// this means we don't know whether an unenumerated naked position exists at
/// all, not that we found one. `instrument_id: None` because no ids are
/// known. Pure.
fn broker_reconciliation_failure(error: String) -> ErrorItem {
    ErrorItem {
        scope: "broker_unreconciled".to_string(),
        instrument_id: None,
        error: format!(
            "could not verify broker positions against the ledger after the \
             sweep ({error}) -- unable to confirm no position was missed; \
             check the broker directly before assuming the account is flat"
        ),
    }
}

/// The error entry for when the SECOND (post-mop-up) broker-truth check —
/// Minor Finding 2 — couldn't run. Deliberately worded apart from
/// [`broker_reconciliation_failure`] (the pre-mop-up check) so an operator
/// can tell which of the two windows is unverified: this one covers only the
/// gap between the first broker read and the mop-up's own cancels finishing.
/// `instrument_id: None` because no ids are known. Pure.
fn broker_reconciliation_failure_post_mopup(error: String) -> ErrorItem {
    ErrorItem {
        scope: "broker_unreconciled".to_string(),
        instrument_id: None,
        error: format!(
            "could not re-verify broker positions after the mop-up ({error}) -- a \
             position that filled during the mop-up's cancel window would not be \
             caught by this second check; check the broker directly before \
             assuming the account is flat"
        ),
    }
}

/// The mop-up's own-symbol exclusion set (Finding C's bonus): the
/// [`cancel_scope_symbol`](cancel_scope::cancel_scope_symbol) for every
/// unenumerated instrument the registry can resolve. An id the registry
/// cannot resolve (including every `"unresolved:..."` placeholder from
/// [`broker_positions_resolved`]) contributes nothing here — there is no
/// venue symbol to build — but is still reported via
/// [`apply_unenumerated_positions`] regardless; this set only ever makes the
/// mop-up cancel LESS, never affects reporting. Pure: no I/O, takes the
/// registry by reference.
fn mop_up_symbol_exclusions(
    registry: &contracts::registry::Registry,
    unenumerated_ids: &[String],
) -> HashSet<String> {
    unenumerated_ids
        .iter()
        .filter_map(|id| {
            let inst = registry.get(id)?;
            let venue = inst.venues.get("alpaca")?;
            Some(cancel_scope::cancel_scope_symbol(venue))
        })
        .collect()
}

/// The post-sweep mop-up itself (Finding B): list every open order
/// account-wide, then cancel only the ones NOT excluded by
/// [`cancel_scope::ids_to_mop_up`] — never the sweep's own just-submitted
/// closes, never an unenumerated instrument's orders. See `admin::panic`'s
/// module doc ("Post-sweep account-wide mop-up") and [`ids_to_mop_up`]'s doc
/// for why both exclusions exist.
///
/// A failure to even list open orders is reported as a single `cancel`-scoped
/// error, matching the old `cancel::cancel_all`'s degrade-not-propagate
/// behavior for a transport failure on the account-wide call. An individual
/// cancel failure does not stop the rest — one stuck order must not block
/// every other cancel, same rule as [`cancel_scope::cancel_open_orders_for_symbol`].
///
/// # An accepted-but-unacknowledged close can still get mopped up (Minor 3)
///
/// If `place_order` (`submit::alpaca::TradingClient::place_order`) times out
/// *after* Alpaca already accepted the order — the response never reaches
/// `submit::http`'s handler (see its 502 branch,
/// `submit::http::submit_order`), so `flatten::flatten_one` sees this as an
/// `Err` — the sweep never learns that close's `broker_order_id`, so it
/// cannot land in `exclude_order_ids` and this mop-up will cancel that live,
/// accepted close along with everything else. The instrument IS still
/// reported `unprotected` (its `close` is `Err`, which `fold_panic` always
/// treats as naked — see `panic_report`'s doc), so the branch invariant
/// holds and this is strictly better than the old account-wide
/// `cancel::cancel_all`, which offered no report at all. But it means a
/// close that actually reached the broker gets undone by this same sweep,
/// which is surprising enough to write down. No behaviour change follows
/// from this — the alternative (guessing at an unconfirmed close's id) would
/// be worse than the current honest "we don't know, so it's unprotected."
async fn mop_up(
    st: &SubmitState,
    exclude_order_ids: &HashSet<String>,
    exclude_symbols: &HashSet<String>,
) -> (Vec<cancel::CanceledItem>, Vec<ErrorItem>) {
    let raw_orders = match st.client.list_open_orders().await {
        Ok(v) => v,
        Err(e) => {
            return (
                Vec::new(),
                vec![ErrorItem {
                    scope: "cancel".to_string(),
                    instrument_id: None,
                    error: format!("mop-up list_open_orders: {e}"),
                }],
            )
        }
    };
    let ids = cancel_scope::ids_to_mop_up(&raw_orders, exclude_order_ids, exclude_symbols);
    let mut canceled = Vec::with_capacity(ids.len());
    let mut errors = Vec::new();
    for id in ids {
        match st.client.cancel_order_by_id(&id).await {
            Ok(()) => canceled.push(cancel::CanceledItem {
                broker_order_id: id,
                status: "canceled".to_string(),
            }),
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    broker_order_id = %id,
                    "panic mop-up cancel_order_by_id failed"
                );
                errors.push(ErrorItem {
                    scope: "cancel".to_string(),
                    instrument_id: None,
                    error: format!("mop-up cancel {id}: {e}"),
                });
            }
        }
    }
    (canceled, errors)
}

/// Cancel-and-close every non-zero net position, one instrument at a time.
///
/// Idempotent by construction in the same sense `flatten_all` is: an already
/// flat book has no rows to enumerate (`db::net_positions` filters zero nets in
/// SQL), so a repeat call submits nothing. That is **not** a guard against a
/// double-click — fills take time to reach the ledger, so a second sweep
/// seconds later still sees the same non-zero nets and would close them again.
/// `admin::panic_guard` is what prevents that.
pub(crate) async fn panic_all(st: &SubmitState) -> PanicReport {
    let positions = match db::net_positions(&st.pool).await {
        Ok(p) => p,
        Err(e) => return enumeration_failure(format!("net_positions: {e}")),
    };
    let total = positions.len();
    tracing::info!(total, "panic: sequencing per-instrument cancel-then-close");

    if book_exceeds_ttl_assumption(total) {
        // The book exceeds the instrument count `panic_guard::PANIC_GUARD_TTL_NS`
        // was derived assuming (Finding D) -- the TTL backstop may now admit a
        // concurrent second sweep before this one, which is only slow, is
        // actually done. This is observability, not a block: refusing to run
        // an emergency flatten because the book is "too big" would be strictly
        // worse than the guard weakness it flags. An operator watching this
        // metric/log knows to treat the guard's 409 busy-response with extra
        // caution rather than assuming its TTL math still holds.
        metrics::counter!("admin_panic_book_exceeds_ttl_assumption_total").increment(1);
        tracing::warn!(
            total,
            assumed_max = PANIC_GUARD_ASSUMED_MAX_INSTRUMENTS,
            "panic: book exceeds the instrument count panic_guard's TTL backstop was derived \
             for -- the TTL may admit a concurrent sweep before this one is actually done; \
             proceeding anyway (refusing an emergency flatten would be worse), but treat the \
             guard's busy-response with extra caution until this sweep is confirmed complete"
        );
    }

    // The instrument ids the ledger enumerated -- captured before the loop
    // below consumes `positions`. Needed after the sweep to tell a broker
    // position the sweep never even knew about (Finding C) apart from one it
    // did enumerate (whose outcome, success or failure, is already fully
    // accounted for in `report`).
    let enumerated: HashSet<String> = positions.iter().map(|(id, _)| id.clone()).collect();

    let mut outcomes = Vec::with_capacity(total);
    for (i, (instrument_id, net_qty)) in positions.into_iter().enumerate() {
        let index = i + 1;
        tracing::info!(
            instrument_id = %instrument_id,
            index,
            total,
            "panic: cancelling this instrument's orders, then closing it"
        );
        let outcome = panic_one(st, &instrument_id, net_qty).await;
        tracing::info!(
            instrument_id = %instrument_id,
            index,
            total,
            canceled = outcome.canceled_order_ids.len(),
            cancel_failed = outcome.cancel_error.is_some(),
            closed = outcome.close.is_ok(),
            close_shortfall = outcome.close_shortfall.is_some(),
            "panic: instrument settled"
        );
        outcomes.push(outcome);
    }

    let mut report = fold_panic(outcomes);

    // Finding C, part 1: ask the BROKER (not the ledger) what is actually
    // open, before the mop-up runs. `enumerated` (captured before the loop
    // above consumed `positions`) can be stale by the time the sweep
    // finishes -- an entry that filled just before or during the sweep has a
    // REAL broker position with live bracket legs, was never enumerated, and
    // would otherwise lose its protection to the mop-up below with no
    // mention anywhere in `unprotected`. This MUST run before the mop-up
    // cancel (not after), so its output can also shield those instruments'
    // orders from that cancel via `exclude_symbols` below -- best-effort;
    // the reporting further down is what happens regardless of whether that
    // shielding succeeds.
    let (unenumerated, broker_check_error) = match broker_positions_resolved(st).await {
        Ok(broker_positions) => (
            unenumerated_broker_positions(&broker_positions, &enumerated),
            None,
        ),
        Err(e) => (Vec::new(), Some(e)),
    };
    if let Some(e) = &broker_check_error {
        report.errors.push(broker_reconciliation_failure(e.clone()));
    }
    let exclude_symbols = mop_up_symbol_exclusions(&st.registry, &unenumerated);

    // Post-sweep mop-up: catches a resting ENTRY order on an instrument that
    // had NO net position, and so was never touched by the per-instrument
    // loop above (`db::net_positions` only enumerates non-zero nets). Left
    // alone, that order can fill after this sweep answers success and open a
    // brand-new, un-bracketed position.
    //
    // MUST run strictly AFTER the per-instrument sweep above -- never
    // before. Moving it earlier is exactly the bug this whole branch
    // removes: an account-wide cancel strips every position's broker-held
    // bracket/OCO protection before any of them have been closed.
    //
    // Finding B: this is NOT `cancel::cancel_all` (account-wide `DELETE
    // /v2/orders`) any more -- that endpoint cancels indiscriminately and
    // cannot tell the sweep's OWN just-submitted closes apart from anything
    // else. An equity close is `market`/`day`, and `is_emergency` skips the
    // marketability/clock gate, so a panic hit outside regular hours or
    // during a halt can leave that close `queued`-but-open at Alpaca right
    // up until this point -- an unfiltered account-wide cancel would kill
    // that close along with everything else, leaving the position naked
    // with the report still saying `flattened`. `mop_up` below lists open
    // orders first and cancels only the complement of
    // `exclude_order_ids` (the sweep's own submitted broker order ids, from
    // `report.flattened`) and `exclude_symbols` (Finding C's own-position
    // protection, from just above). Do not "tidy" this back to
    // `cancel::cancel_all` or move it above the loop.
    tracing::info!("panic: per-instrument sweep complete, mopping up any remaining resting orders");
    let exclude_order_ids: HashSet<String> = report
        .flattened
        .iter()
        .filter_map(|item| item.broker_order_id.clone())
        .collect();
    let (extra_canceled, extra_cancel_errors) =
        mop_up(st, &exclude_order_ids, &exclude_symbols).await;
    tracing::info!(
        canceled = extra_canceled.len(),
        errors = extra_cancel_errors.len(),
        "panic: mop-up complete"
    );
    report.canceled.extend(extra_canceled);
    report.errors.extend(extra_cancel_errors);

    // Finding C, part 2: fold the broker-truth findings in AFTER the mop-up
    // cancel, so `unprotected` reflects the sweep's complete final picture.
    // These instruments are reported regardless of whether `exclude_symbols`
    // managed to shield their orders above -- the reporting is the
    // non-negotiable half of Finding C even when the shielding is only
    // best-effort.
    if !unenumerated.is_empty() {
        metrics::counter!("admin_panic_unenumerated_broker_positions_total")
            .increment(unenumerated.len() as u64);
        tracing::error!(
            unenumerated = ?unenumerated,
            "panic: broker reports open position(s) the ledger-driven sweep never \
             enumerated -- treating as UNPROTECTED"
        );
    }
    apply_unenumerated_positions(&mut report, unenumerated);

    // Minor Finding 2 (the TOCTOU residual): everything above -- both the
    // mop-up's `exclude_symbols` shielding and the `unprotected` reporting
    // just folded in -- derives from the ONE broker-truth read taken before
    // the mop-up ran. A position that fills AFTER that snapshot but whose
    // legs appear in the mop-up's own open-orders listing is neither
    // excluded from that cancel nor reported anywhere: stripped protection,
    // nothing in `unprotected`. The window is real but short (one paced
    // list plus N paced cancels), and it is the exact hole Finding C exists
    // to close -- so close it the same way: read broker truth again, now
    // that the mop-up is done, and fold it through the same
    // [`apply_unenumerated_positions`]. By this point it is too late to
    // shield those orders from the cancel that already ran, but reporting
    // them is still the non-negotiable half of the fix -- an operator told
    // "this one may be naked" can act; an operator told nothing cannot.
    let (unenumerated_post_mopup, broker_check_error_2) = match broker_positions_resolved(st).await
    {
        Ok(broker_positions) => (
            unenumerated_broker_positions(&broker_positions, &enumerated),
            None,
        ),
        Err(e) => (Vec::new(), Some(e)),
    };
    if let Some(e) = &broker_check_error_2 {
        report
            .errors
            .push(broker_reconciliation_failure_post_mopup(e.clone()));
    }
    if !unenumerated_post_mopup.is_empty() {
        metrics::counter!("admin_panic_unenumerated_broker_positions_total")
            .increment(unenumerated_post_mopup.len() as u64);
        tracing::error!(
            unenumerated = ?unenumerated_post_mopup,
            "panic: broker reports open position(s) unenumerated on a SECOND check taken \
             after the mop-up -- treating as UNPROTECTED (Minor Finding 2: caught between \
             the pre-mop-up broker read and the mop-up's own cancels)"
        );
    }
    apply_unenumerated_positions(&mut report, unenumerated_post_mopup);

    if report.unprotected.is_empty() {
        tracing::info!(
            total,
            flattened = report.flattened.len(),
            "panic: complete, no positions left unprotected"
        );
    } else {
        metrics::counter!("admin_panic_unprotected_total")
            .increment(report.unprotected.len() as u64);
        tracing::error!(
            unprotected = ?report.unprotected,
            "panic: positions left UNPROTECTED -- their close did not succeed, so no broker-held stop is confirmed resting (cancelled, never found, or the cancel itself errored)"
        );
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::admin::http::{panic_status, Summary};
    use axum::http::StatusCode;

    #[test]
    fn an_enumeration_failure_reports_an_error_not_a_clean_empty_sweep() {
        // If we cannot read the ledger we know nothing about the book. An
        // empty PanicReport would serialize as a clean success and tell the
        // operator every position is fine.
        let report = enumeration_failure("net_positions: connection closed".to_string());
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].scope, "flatten");
        assert_eq!(report.errors[0].instrument_id, None);
        assert!(report.errors[0].error.contains("net_positions"));
        assert!(report.canceled.is_empty());
        assert!(report.flattened.is_empty());
    }

    #[test]
    fn an_enumeration_failure_answers_500() {
        // No instrument ids are known, so `unprotected` is necessarily empty --
        // the non-empty `errors` is what must keep this off a 200.
        let report = enumeration_failure("net_positions: connection closed".to_string());
        assert!(report.unprotected.is_empty());
        let summary = Summary {
            canceled: report.canceled,
            flattened: report.flattened,
            errors: report.errors,
            unprotected: report.unprotected,
        };
        assert_eq!(panic_status(&summary), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn a_lost_task_reports_an_error_under_a_scope_distinct_from_enumeration_failure() {
        // task_lost and enumeration_failure are different situations (sweep
        // never started vs. sweep's outcome is unknown) and must not share a
        // scope, or an operator (or downstream code) could not tell them
        // apart in `errors`.
        let report = task_lost("task 7 panicked".to_string());
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].scope, "panic_task");
        assert_ne!(report.errors[0].scope, "flatten");
        assert_eq!(report.errors[0].instrument_id, None);
        assert!(report.errors[0].error.contains("task 7 panicked"));
    }

    #[test]
    fn a_lost_task_does_not_fabricate_unprotected_instrument_ids() {
        // We genuinely do not know which instruments (if any) the lost task
        // touched -- guessing would be worse than reporting nothing here, so
        // `unprotected` stays empty even though the wording elsewhere makes
        // clear that "empty" does not mean "safe" in this case.
        let report = task_lost("panicked".to_string());
        assert!(report.unprotected.is_empty());
        assert!(report.canceled.is_empty());
        assert!(report.flattened.is_empty());
    }

    #[test]
    fn a_lost_task_answers_500() {
        let report = task_lost("panicked".to_string());
        let summary = Summary {
            canceled: report.canceled,
            flattened: report.flattened,
            errors: report.errors,
            unprotected: report.unprotected,
        };
        assert_eq!(panic_status(&summary), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn a_lost_task_error_tells_the_operator_state_is_unknown_and_to_check_manually() {
        // Under-reporting costs an operator a stop they believe exists
        // (panic_report's stated asymmetry) -- the wording is the only
        // signal available here since `unprotected` can't carry it, so it
        // has to say plainly that positions may be unprotected and that a
        // manual check is needed.
        let report = task_lost("panicked".to_string());
        let msg = &report.errors[0].error;
        assert!(msg.to_lowercase().contains("unknown"), "{msg}");
        assert!(msg.to_lowercase().contains("check"), "{msg}");
        assert!(
            msg.to_lowercase().contains("position") || msg.to_lowercase().contains("protected"),
            "{msg}"
        );
    }

    #[test]
    fn a_tally_with_no_failures_has_no_cancel_error() {
        let tally = CancelTally {
            canceled: 3,
            failed: 0,
        };
        assert_eq!(cancel_error_message(tally, "AAPL"), None);
    }

    #[test]
    fn a_partial_cancel_failure_names_the_symbol_and_both_counts() {
        let tally = CancelTally {
            canceled: 1,
            failed: 1,
        };
        let msg = cancel_error_message(tally, "AAPL").expect("a partial failure is an error");
        assert!(msg.contains("1 of 2"), "{msg}");
        assert!(msg.contains("AAPL"), "{msg}");
    }

    #[test]
    fn a_total_cancel_failure_still_reports_zero_canceled() {
        let tally = CancelTally {
            canceled: 0,
            failed: 2,
        };
        let msg = cancel_error_message(tally, "BTC/USD").expect("all-failed is still an error");
        assert!(msg.contains("2 of 2"), "{msg}");
    }

    // -- close_shortfall_message: Finding 1 --

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn flattened_item(qty: &str) -> FlattenedItem {
        FlattenedItem {
            instrument_id: "AAPL.US".to_string(),
            qty: qty.to_string(),
            status: "submitted".to_string(),
            broker_order_id: Some("b1".to_string()),
        }
    }

    #[test]
    fn an_exact_close_has_no_shortfall_message() {
        assert_eq!(
            close_shortfall_message(d("10"), &flattened_item("10"), AssetClass::UsEquity),
            None
        );
    }

    #[test]
    fn a_crypto_fee_shave_dust_close_has_no_shortfall_message() {
        assert_eq!(
            close_shortfall_message(d("1.0"), &flattened_item("0.997"), AssetClass::Crypto),
            None
        );
    }

    #[test]
    fn the_same_fee_shave_dust_gap_is_a_shortfall_on_an_equity() {
        // Finding A: equities get ZERO tolerance -- the exact gap that's dust
        // on crypto is a reportable shortfall on an equity, because equities
        // have no notional-order fee shave to legitimately produce it.
        assert!(
            close_shortfall_message(d("1.0"), &flattened_item("0.997"), AssetClass::UsEquity)
                .is_some()
        );
    }

    #[test]
    fn a_material_shortfall_produces_a_message_naming_both_quantities() {
        let msg = close_shortfall_message(d("10"), &flattened_item("3"), AssetClass::UsEquity)
            .expect("a material gap must be reported");
        assert!(msg.contains('3'), "{msg}");
        assert!(msg.contains("10"), "{msg}");
        assert!(msg.to_lowercase().contains("stop"), "{msg}");
    }

    #[test]
    fn a_short_covers_full_abs_net_qty_has_no_shortfall_message() {
        // Short covers are unclamped by close::closeable_side_qty -- the
        // submitted qty always equals abs(net_qty), so this is unaffected by
        // the dust tolerance the same way a long's exact match is, on either
        // asset class.
        assert_eq!(
            close_shortfall_message(d("-3"), &flattened_item("3"), AssetClass::UsEquity),
            None
        );
        assert_eq!(
            close_shortfall_message(d("-3"), &flattened_item("3"), AssetClass::Crypto),
            None
        );
    }

    #[test]
    fn an_unparseable_submitted_qty_is_reported_rather_than_trusted() {
        // Unreachable in production (our own Decimal::to_string() output),
        // but if it ever happened, failing closed is the only acceptable
        // behavior -- silently trusting an unconfirmed close would violate
        // the branch's central invariant.
        let msg = close_shortfall_message(
            d("10"),
            &flattened_item("not-a-decimal"),
            AssetClass::Crypto,
        )
        .expect("an unparseable qty must not be silently trusted");
        assert!(msg.to_lowercase().contains("unconfirmed"), "{msg}");
    }

    // -- book_exceeds_ttl_assumption: Finding D --

    #[test]
    fn a_book_at_or_under_the_assumed_ceiling_does_not_exceed_it() {
        assert!(!book_exceeds_ttl_assumption(
            PANIC_GUARD_ASSUMED_MAX_INSTRUMENTS
        ));
        assert!(!book_exceeds_ttl_assumption(1));
        assert!(!book_exceeds_ttl_assumption(0));
    }

    #[test]
    fn a_book_over_the_assumed_ceiling_exceeds_it() {
        assert!(book_exceeds_ttl_assumption(
            PANIC_GUARD_ASSUMED_MAX_INSTRUMENTS + 1
        ));
    }

    // -- unenumerated_broker_positions / apply_unenumerated_positions: Finding C --

    fn broker_pos(id: &str, qty: &str) -> ResolvedBrokerPosition {
        ResolvedBrokerPosition {
            instrument_id: id.to_string(),
            qty: d(qty),
        }
    }

    #[test]
    fn a_broker_position_the_ledger_enumerated_is_not_flagged() {
        let enumerated: HashSet<String> = ["AAPL.US".to_string()].into_iter().collect();
        let broker_positions = vec![broker_pos("AAPL.US", "10")];
        assert!(unenumerated_broker_positions(&broker_positions, &enumerated).is_empty());
    }

    #[test]
    fn a_broker_position_the_ledger_never_enumerated_is_flagged() {
        // THE CASE FINDING C EXISTS FOR: a fill that landed during/just
        // before the sweep, ahead of reconcile, so db::net_positions never
        // saw it and the per-instrument loop never touched it.
        let enumerated: HashSet<String> = ["AAPL.US".to_string()].into_iter().collect();
        let broker_positions = vec![broker_pos("AAPL.US", "10"), broker_pos("SOXL.US", "5")];
        assert_eq!(
            unenumerated_broker_positions(&broker_positions, &enumerated),
            vec!["SOXL.US".to_string()]
        );
    }

    #[test]
    fn a_zero_qty_broker_position_is_never_flagged_even_if_unenumerated() {
        let enumerated: HashSet<String> = HashSet::new();
        let broker_positions = vec![broker_pos("SOXL.US", "0")];
        assert!(unenumerated_broker_positions(&broker_positions, &enumerated).is_empty());
    }

    #[test]
    fn an_unresolved_broker_symbol_is_flagged_too_never_silently_dropped() {
        let enumerated: HashSet<String> = HashSet::new();
        let broker_positions = vec![broker_pos("unresolved:XYZUSD", "1")];
        assert_eq!(
            unenumerated_broker_positions(&broker_positions, &enumerated),
            vec!["unresolved:XYZUSD".to_string()]
        );
    }

    #[test]
    fn apply_unenumerated_positions_adds_one_error_and_one_unprotected_entry_each() {
        let mut report = PanicReport::default();
        apply_unenumerated_positions(&mut report, vec!["SOXL.US".to_string()]);
        assert_eq!(report.unprotected, vec!["SOXL.US".to_string()]);
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].scope, "broker_unreconciled");
        assert_eq!(report.errors[0].instrument_id.as_deref(), Some("SOXL.US"));
    }

    #[test]
    fn apply_unenumerated_positions_does_not_double_push_an_already_unprotected_id() {
        let mut report = PanicReport {
            unprotected: vec!["SOXL.US".to_string()],
            ..Default::default()
        };
        apply_unenumerated_positions(&mut report, vec!["SOXL.US".to_string()]);
        assert_eq!(report.unprotected, vec!["SOXL.US".to_string()]);
    }

    #[test]
    fn broker_reconciliation_failure_carries_no_instrument_id() {
        let item = broker_reconciliation_failure("list_positions: timed out".to_string());
        assert_eq!(item.scope, "broker_unreconciled");
        assert_eq!(item.instrument_id, None);
        assert!(item.error.contains("timed out"));
    }

    // -- broker_reconciliation_failure_post_mopup: Minor Finding 2 --

    #[test]
    fn broker_reconciliation_failure_post_mopup_carries_no_instrument_id() {
        let item =
            broker_reconciliation_failure_post_mopup("list_positions: timed out".to_string());
        assert_eq!(item.scope, "broker_unreconciled");
        assert_eq!(item.instrument_id, None);
        assert!(item.error.contains("timed out"));
    }

    #[test]
    fn broker_reconciliation_failure_post_mopup_is_worded_distinctly_from_the_pre_mopup_one() {
        // An operator reading `errors` must be able to tell which of the two
        // broker-truth windows is unverified -- identical wording would hide
        // that the failures cover different gaps.
        let pre = broker_reconciliation_failure("x".to_string());
        let post = broker_reconciliation_failure_post_mopup("x".to_string());
        assert_ne!(pre.error, post.error);
        assert!(
            post.error.to_lowercase().contains("mop-up"),
            "{}",
            post.error
        );
    }

    // -- mop_up_symbol_exclusions: Finding C's own-position mop-up shielding --

    #[test]
    fn mop_up_symbol_exclusions_resolves_a_known_unenumerated_instruments_venue_symbol() {
        let registry = contracts::registry::Registry::load_default().unwrap();
        let exclusions = mop_up_symbol_exclusions(&registry, &["BTC-USD.X".to_string()]);
        assert!(exclusions.contains("BTC/USD"));
    }

    #[test]
    fn mop_up_symbol_exclusions_skips_an_unresolvable_placeholder_id() {
        let registry = contracts::registry::Registry::load_default().unwrap();
        let exclusions = mop_up_symbol_exclusions(&registry, &["unresolved:XYZUSD".to_string()]);
        assert!(exclusions.is_empty());
    }
}
