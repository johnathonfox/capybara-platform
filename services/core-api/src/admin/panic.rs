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
//! `close_shortfall_message` only ever compares against the LEDGER's own
//! target (`net_qty`), so it cannot catch a ledger that under-counts the
//! true broker quantity from the start — that instrument's close matches
//! its own (wrong) target perfectly and reports no shortfall at all. Broker
//! truth is the only thing that can catch that (I9); see
//! [`naked_broker_positions`] below, under "The broker-truth check compares
//! QUANTITIES, not just presence".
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
//! (`report.flattened`), and the venue symbols of any broker position this
//! sweep has flagged as still open (from a broker-truth positions read —
//! see [`broker_positions_resolved`] and [`naked_broker_positions`]).
//!
//! # The broker-truth check compares QUANTITIES, not just presence (I9)
//!
//! [`naked_broker_positions`] used to be `unenumerated_broker_positions`: it
//! flagged a broker position only when its instrument id never appeared in
//! `db::net_positions` at all. That left a gap live verification found
//! (I9): an instrument the ledger DID enumerate, but under-counted, closes
//! "cleanly" against its own too-small target — [`close_shortfall_message`]
//! only ever compares a close's submitted qty against the LEDGER's own
//! number, so it reports no shortfall either — and the remainder of the
//! real broker position is left with zero orders and no mention anywhere.
//! [`naked_broker_positions`] now compares broker-truth quantity for EVERY
//! resolved position, enumerated or not: an enumerated instrument's residual
//! is checked against the full quantity the sweep intended to close for it,
//! through `close::naked_residual_shortfall` (so a legitimate crypto fee
//! shave is still not reported as naked); an instrument never enumerated at
//! all gets no such tolerance, since there is no legitimate source for any
//! gap on a position the ledger never knew existed.
//!
//! `naked_residual_shortfall` is deliberately NOT `close::
//! partial_close_shortfall` reused with different arguments (I9 Minor Finding
//! 1, live-verified after the original I9 fix): that function's dust
//! tolerance is denominated by its `target_qty` argument, which for THIS
//! caller is the ledger's own (possibly wrong) target -- the exact number
//! this whole check exists to distrust. An over-counted target manufactures
//! arbitrary relative headroom (ledger target 10 against a real 0.04
//! residual is 0.4%, comfortably under the 0.50% crypto bound, yet 0.04 is
//! more than 10x a genuine fee-shave residue), so `naked_residual_shortfall`
//! adds an absolute floor alongside the relative tolerance -- see its doc in
//! `submit::close` for the full derivation. This also fixes I9 Minor Finding
//! 2: [`broker_positions_resolved`]'s `Decimal::ONE` parse fallback used to
//! land inside the old relative-only tolerance against a large enough target
//! and be silently forgiven, defeating its "fail toward reporting" intent;
//! the absolute floor closes that gap too. **The guarantee this makes
//! now: after the full sweep and mop-up, any broker position still open
//! beyond dust is named in `unprotected` — whether or not the ledger ever
//! enumerated it, and whether or not the ledger's number for it was
//! right.** That broker-truth read is also what makes those positions
//! reportable: [`apply_naked_positions`] files each one under `unprotected`,
//! unconditionally, whether or not the exclusion above managed to keep its
//! orders un-cancelled — the reporting is the non-negotiable half of this
//! fix, the exclusion is best-effort on top of it.
//!
//! That single broker-truth read is itself a TOCTOU window (Minor Finding
//! 2): it is taken once, before the mop-up runs, so a position that fills
//! *after* it — during the mop-up's own paced list-then-cancel — is neither
//! excluded from that cancel nor reported. `panic_all` closes this by taking
//! a SECOND broker-truth read after the mop-up completes and folding it
//! through the same [`apply_naked_positions`]. That second read can no
//! longer shield anything (the mop-up already ran), but it still reports
//! it, which is the half of this fix that actually matters.

use contracts::registry::AssetClass;
use rust_decimal::Decimal;
use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use crate::submit::alpaca::VendorError;
use crate::submit::cancel_scope::{self, CancelTally};
use crate::submit::close;
use crate::submit::{db, SubmitState};

use super::cancel;
use super::flatten::{self, ErrorItem, FlattenedItem};
use super::panic_guard::PANIC_GUARD_ASSUMED_MAX_INSTRUMENTS;
use super::panic_report::{
    confirm_against_broker, fold_panic, mark_unconfirmable, InstrumentPanic, PanicReport,
};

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
    let Some(inst) = st.registry.instrument(instrument_id) else {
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

/// How long a panic waits for a protective placement on the same instrument
/// before acting without the lock. Short: a panic must never be held up.
const DEFAULT_PANIC_INSTRUMENT_LOCK_WAIT_MS: u64 = 3_000;

/// #79, for an emergency sweep. The protection sweep must not re-arm a stop
/// between a sweep's position read and its close: the stop would reserve the
/// balance the close needs, or rest on a flat account once the close fills.
/// So take the same instrument lock the sweep and Close use -- but an
/// emergency is never BLOCKED by it: after a short wait it proceeds anyway,
/// and says so. `None` means it is proceeding unlocked.
///
/// Shared by panic (held across its cancel AND close) and flatten-all (held
/// across `flatten_one`). The lock is a Postgres advisory lock taken on its
/// own transaction, so it is not re-entrant across connections: it belongs to
/// the sweep's per-instrument step, not inside `flatten_one`, which panic
/// already calls while holding it.
pub(crate) async fn emergency_instrument_lock(
    st: &SubmitState,
    instrument_id: &str,
    sweep: &'static str,
) -> Option<crate::submit::protect::db::InstrumentLock> {
    let wait = std::time::Duration::from_millis(common::config::env_parse(
        "PANIC_INSTRUMENT_LOCK_WAIT_MS",
        DEFAULT_PANIC_INSTRUMENT_LOCK_WAIT_MS,
    ));
    match crate::submit::protect::db::lock_instrument(&st.pool, instrument_id, wait).await {
        Ok(Some(lock)) => Some(lock),
        Ok(None) => {
            tracing::warn!(
                instrument_id,
                sweep,
                "emergency sweep proceeding without the instrument lock: a protective placement held it"
            );
            None
        }
        Err(e) => {
            tracing::warn!(instrument_id, sweep, error = %e, "emergency sweep proceeding without the instrument lock");
            None
        }
    }
}

/// Cancel this instrument's protection, then immediately close it. The two
/// steps are adjacent on purpose — this ordering is the whole fix.
async fn panic_one(st: &SubmitState, instrument_id: &str, net_qty: Decimal) -> InstrumentPanic {
    // Held across the cancel AND the close; see `emergency_instrument_lock`.
    let _instrument_lock = emergency_instrument_lock(st, instrument_id, "panic").await;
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
                .instrument(instrument_id)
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
/// number" stance). This genuinely fails toward reporting even against a
/// large enumerated target as of I9 Minor Finding 2:
/// `close::naked_residual_shortfall`'s absolute floor (`submit::close`)
/// catches this `1` regardless of how large `target` is, where the old
/// relative-only tolerance could let it land inside the forgiven range.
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
                .resolve_broker("alpaca", &p.symbol, p.asset_class.as_deref())
                .map(|id| id.into_owned())
                .unwrap_or_else(|| format!("unresolved:{}", p.symbol));
            ResolvedBrokerPosition { instrument_id, qty }
        })
        .collect())
}

/// Which resolved broker positions remain materially open after the full
/// sweep — the generalised Finding C / I9 check. A broker position lands
/// here whenever its quantity did not return to (effectively) zero, whether
/// or not the ledger-driven per-instrument loop above ever enumerated it:
///
/// - **Never enumerated** (`enumerated_targets` has no entry for its
///   instrument id): there is no ledger-known target to compare against, so
///   ANY non-zero broker qty is reported unconditionally, with no dust
///   tolerance applied — there is no legitimate fee-shave source for a
///   position the ledger never knew existed. This is the original Finding C
///   case: a fill that landed just before or during the sweep, ahead of
///   reconcile, so `db::net_positions` never saw it.
/// - **Enumerated** (present in `enumerated_targets`, mapped to
///   `net_qty.abs()` — the FULL quantity the sweep intended to close for
///   it): the broker-truth residual (`p.qty.abs()`) is compared against that
///   target through [`close::naked_residual_shortfall`], asset-class-aware.
///   This is the I9 fix: `close_shortfall_message` only ever compares a
///   close's submitted qty against the LEDGER's own (possibly wrong) target,
///   so a ledger that under-counts the true broker qty closes "cleanly"
///   against its own too-small number and reports no shortfall at all.
///   Measured against broker truth instead, an under-counted ledger produces
///   a residual many multiples of its own target and is reported regardless
///   of tolerance — the original live-verification failure (I9) this
///   generalisation exists to close. `naked_residual_shortfall` (not
///   `close_shortfall_message`'s `partial_close_shortfall`) is used here
///   specifically because a relative-only tolerance denominated by this same
///   untrusted `target` can be defeated the other way too — an OVER-counted
///   ledger target can make a real residual look like tiny dust as a
///   fraction of it (I9 Minor Finding 1); see that function's doc in
///   `submit::close` for the absolute-floor fix and why it cannot be folded
///   back into `partial_close_shortfall` without changing that function's
///   behaviour for its original (correctly ledger-denominated) caller.
///
/// A zero-qty broker position is never flagged, enumerated or not — nothing
/// to protect. `enumerated_targets`' values are assumed strictly positive
/// (an id only appears there when `db::net_positions` returned a non-zero
/// net for it — see `panic_all`), so a present-but-zero target is not a
/// reachable case; if it somehow occurred, `naked_residual_shortfall`
/// returns `Some` (material) for a non-positive target — deliberately the
/// opposite of `partial_close_shortfall`'s "non-positive target is never a
/// shortfall" rule, because here a non-positive target signals "no
/// legitimate target to compare against," not "nothing to close." Pure:
/// no I/O.
/// Instrument ids the broker reports a **non-zero** position in.
///
/// The positive half of broker truth, and the input to
/// `panic_report::confirm_against_broker`. Distinct from
/// [`naked_broker_positions`], which answers "what did this sweep fail to
/// close"; this answers "what does the broker hold at all", which is the only
/// thing that can clear a close failure out of `unprotected`.
///
/// A zero-quantity entry counts as NOT held — the broker listing an instrument
/// at zero is the broker saying the position is gone. Pure.
fn broker_held_instrument_ids(broker_positions: &[ResolvedBrokerPosition]) -> Vec<String> {
    broker_positions
        .iter()
        .filter(|p| p.qty != Decimal::ZERO)
        .map(|p| p.instrument_id.clone())
        .collect()
}

fn naked_broker_positions(
    registry: &contracts::registry::Registry,
    broker_positions: &[ResolvedBrokerPosition],
    enumerated_targets: &HashMap<String, Decimal>,
) -> Vec<String> {
    broker_positions
        .iter()
        .filter(|p| {
            if p.qty == Decimal::ZERO {
                return false;
            }
            let Some(target) = enumerated_targets.get(&p.instrument_id) else {
                return true;
            };
            let asset_class = registry
                .instrument(&p.instrument_id)
                .map(|inst| inst.asset_class)
                // Unresolvable while still enumerated shouldn't happen (the
                // sweep already resolved it to reach this point), but default
                // to UsEquity's ZERO tolerance -- fail toward reporting, not
                // toward hiding a residual, mirroring close_shortfall_message.
                .unwrap_or(AssetClass::UsEquity);
            let residual = p.qty.abs();
            close::naked_residual_shortfall(residual, *target, asset_class).is_some()
        })
        .map(|p| p.instrument_id.clone())
        .collect()
}

/// Fold every naked broker position ([`naked_broker_positions`]) into the
/// report as `unprotected`, each under its own `broker_unreconciled`-scoped
/// error naming it — mirrors how `fold_panic` reports every other
/// unprotected reason, so an operator reading `errors` always finds a reason
/// next to every id in `unprotected`. The message is deliberately agnostic
/// between "never enumerated" and "enumerated but under-counted" — both
/// describe a real broker position this sweep did not fully close, and an
/// operator's next step (check the broker, close it manually if still
/// unresolved) is identical either way. Guards against double-push the same
/// way `fold_panic` does. Pure.
fn apply_naked_positions(report: &mut PanicReport, ids: Vec<String>) {
    for id in ids {
        report.errors.push(ErrorItem {
            scope: "broker_unreconciled".to_string(),
            instrument_id: Some(id.clone()),
            error: format!(
                "broker reports a non-zero position in {id} that this panic sweep did \
                 not fully close -- either the ledger never enumerated it, or the \
                 ledger's recorded quantity under-counted the broker's true position, \
                 so the close attempted against that number (if any) fell short. No \
                 further close was attempted for the remainder; check whether \
                 protective orders are still resting and close it manually if not."
            ),
        });
        if !report.unprotected.contains(&id) {
            report.unprotected.push(id);
        }
    }
}

/// The error entry for when the broker-truth check itself couldn't run.
/// Distinct from [`apply_naked_positions`]'s per-instrument errors: this
/// means we don't know whether a naked position exists at all, not that we
/// found one. `instrument_id: None` because no ids are known. Pure.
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
/// instrument [`naked_broker_positions`] flagged (never enumerated, or
/// enumerated but under-counted) that the registry can resolve. An id the
/// registry cannot resolve (including every `"unresolved:..."` placeholder
/// from [`broker_positions_resolved`]) contributes nothing here — there is
/// no venue symbol to build — but is still reported via
/// [`apply_naked_positions`] regardless; this set only ever makes the
/// mop-up cancel LESS, never affects reporting.
///
/// For an enumerated-but-under-counted instrument this is **not** simply a
/// no-op layered harmlessly on top of that instrument's earlier scoped
/// cancel (Minor Finding 3): it changes what the mop-up does whenever that
/// earlier cancel did not, in fact, clear every resting order on the symbol.
/// Two concrete cases:
///
/// - The instrument's own [`scoped_cancel`] earlier in the sweep partially
///   or wholly failed (its `cancel_error` is `Some`) — some of its resting
///   orders, protective or otherwise, are still open when the mop-up runs.
///   Without this exclusion the mop-up would sweep those up; with it, they
///   survive the panic.
/// - A resting **entry** order gets placed on that symbol in the window
///   between the instrument's own scoped cancel and this mop-up running —
///   the panic sweep does not block ordinary order submission elsewhere in
///   the system. That order was never touched by the earlier cancel (it
///   didn't exist yet) and would otherwise be exactly the kind of stray
///   resting order the mop-up exists to catch.
///
/// In both cases this exclusion means that order now survives the panic
/// where it would previously (absent this exclusion) have been mopped up.
/// The behaviour is still directionally safe: the instrument is unconditionally
/// reported `unprotected` by [`apply_naked_positions`] regardless of whether
/// this exclusion kept its orders un-cancelled, so the branch's invariant —
/// never leave a position unprotected without saying so — holds either way,
/// and it is consistent with the same trade-off already accepted for a
/// never-enumerated instrument. But it is not a no-op, and an operator acting
/// on `unprotected` should not assume this symbol's resting orders were
/// necessarily cleared by the sweep. Pure: no I/O, takes the registry by
/// reference.
fn mop_up_symbol_exclusions(
    registry: &contracts::registry::Registry,
    naked_ids: &[String],
) -> HashSet<String> {
    naked_ids
        .iter()
        .filter_map(|id| {
            let inst = registry.instrument(id)?;
            let venue = inst.venues.get("alpaca")?;
            Some(cancel_scope::cancel_scope_symbol(venue))
        })
        .collect()
}

/// The post-sweep mop-up itself (Finding B): list every open order
/// account-wide, then cancel only the ones NOT excluded by
/// [`cancel_scope::ids_to_mop_up`] — never the sweep's own just-submitted
/// closes, never a [`naked_broker_positions`]-flagged instrument's orders.
/// See `admin::panic`'s module doc ("Post-sweep account-wide mop-up") and
/// [`ids_to_mop_up`]'s doc for why both exclusions exist.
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

    // The FULL quantity the ledger believed each instrument held --
    // captured before the loop below consumes `positions`, as
    // `net_qty.abs()` per instrument id. Needed after the sweep to compare
    // broker truth against: an id present here had a real close attempt
    // against this recorded target (I9 -- that target can itself be wrong,
    // which is exactly what `naked_broker_positions` catches); an id absent
    // here was never enumerated at all (the original Finding C case).
    let enumerated_targets: HashMap<String, Decimal> = positions
        .iter()
        .map(|(id, net_qty)| (id.clone(), net_qty.abs()))
        .collect();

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

    // Finding C / I9, part 1: ask the BROKER (not the ledger) what is
    // actually open, before the mop-up runs. `enumerated_targets` (captured
    // before the loop above consumed `positions`) can itself be stale OR
    // WRONG by the time the sweep finishes -- an entry that filled just
    // before or during the sweep has a REAL broker position with live
    // bracket legs the ledger never enumerated at all (Finding C), and an
    // entry the ledger DID enumerate can still under-count the broker's true
    // quantity (I9), closing "cleanly" against its own too-small target
    // while the remainder stays open. Either way this would otherwise lose
    // its protection to the mop-up below with no mention anywhere in
    // `unprotected`. This MUST run before the mop-up cancel (not after), so
    // its output can also shield those instruments' orders from that cancel
    // via `exclude_symbols` below -- best-effort; the reporting further down
    // is what happens regardless of whether that shielding succeeds.
    let (naked, broker_check_error) = match broker_positions_resolved(st).await {
        Ok(broker_positions) => (
            naked_broker_positions(&st.registry, &broker_positions, &enumerated_targets),
            None,
        ),
        Err(e) => (Vec::new(), Some(e)),
    };
    if let Some(e) = &broker_check_error {
        report.errors.push(broker_reconciliation_failure(e.clone()));
    }
    let exclude_symbols = mop_up_symbol_exclusions(&st.registry, &naked);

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

    // Finding C / I9, part 2: fold the broker-truth findings in AFTER the
    // mop-up cancel, so `unprotected` reflects the sweep's complete final
    // picture. These instruments are reported regardless of whether
    // `exclude_symbols` managed to shield their orders above -- the
    // reporting is the non-negotiable half of this check even when the
    // shielding is only best-effort.
    if !naked.is_empty() {
        metrics::counter!("admin_panic_naked_broker_positions_total").increment(naked.len() as u64);
        tracing::error!(
            naked = ?naked,
            "panic: broker reports open position(s) this sweep did not fully close -- \
             treating as UNPROTECTED"
        );
    }
    apply_naked_positions(&mut report, naked);

    // Minor Finding 2 (the TOCTOU residual): everything above -- both the
    // mop-up's `exclude_symbols` shielding and the `unprotected` reporting
    // just folded in -- derives from the ONE broker-truth read taken before
    // the mop-up ran. A position that fills AFTER that snapshot but whose
    // legs appear in the mop-up's own open-orders listing is neither
    // excluded from that cancel nor reported anywhere: stripped protection,
    // nothing in `unprotected`. The window is real but short (one paced
    // list plus N paced cancels), and it is the exact hole this check exists
    // to close -- so close it the same way: read broker truth again, now
    // that the mop-up is done, and fold it through the same
    // [`apply_naked_positions`]. By this point it is too late to shield
    // those orders from the cancel that already ran, but reporting them is
    // still the non-negotiable half of the fix -- an operator told "this one
    // may be naked" can act; an operator told nothing cannot.
    let (naked_post_mopup, broker_held, broker_check_error_2) =
        match broker_positions_resolved(st).await {
            Ok(broker_positions) => (
                naked_broker_positions(&st.registry, &broker_positions, &enumerated_targets),
                // B5-BL9: the positive half of the same read. `Some` means the
                // read SUCCEEDED, which is what licenses clearing anything.
                Some(broker_held_instrument_ids(&broker_positions)),
                None,
            ),
            Err(e) => (Vec::new(), None, Some(e)),
        };
    if let Some(e) = &broker_check_error_2 {
        report
            .errors
            .push(broker_reconciliation_failure_post_mopup(e.clone()));
    }
    if !naked_post_mopup.is_empty() {
        metrics::counter!("admin_panic_naked_broker_positions_total")
            .increment(naked_post_mopup.len() as u64);
        tracing::error!(
            naked = ?naked_post_mopup,
            "panic: broker reports open position(s) not fully closed, on a SECOND check \
             taken after the mop-up -- treating as UNPROTECTED (Minor Finding 2: caught \
             between the pre-mop-up broker read and the mop-up's own cancels)"
        );
    }
    apply_naked_positions(&mut report, naked_post_mopup);

    // B5-BL9. Until here, `unprotected` holds every close that failed for ANY
    // reason -- including a `nothing closeable` refusal against ledger dust the
    // broker never held, which fires this screen's loudest alarm in ordinary
    // operation and teaches an operator to skim past it.
    //
    // Reclassify AFTER `apply_naked_positions`, never before: that call adds
    // the instruments the broker positively holds, and they are by definition
    // in `broker_held`, so they survive the partition untouched. Running it
    // first would clear entries the very next line puts back.
    //
    // The two arms are deliberately not interchangeable. A SUCCESSFUL read
    // saying "no position" is positive evidence from the authoritative source.
    // A read that never happened is evidence of nothing, and calling it either
    // safe or dangerous would be inventing a broker answer.
    match broker_held {
        Some(held) => confirm_against_broker(&mut report, &held),
        None => mark_unconfirmable(&mut report),
    }
    if !report.confirmed_flat.is_empty() {
        tracing::info!(
            confirmed_flat = ?report.confirmed_flat,
            "panic: close refused, but broker truth confirms these are flat -- not an exposure"
        );
    }
    if !report.unconfirmed.is_empty() {
        metrics::counter!("admin_panic_unconfirmed_total")
            .increment(report.unconfirmed.len() as u64);
        tracing::error!(
            unconfirmed = ?report.unconfirmed,
            "panic: close refused AND the confirming broker read failed -- state UNKNOWN, check the broker"
        );
    }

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
            ..Default::default()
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
            ..Default::default()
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

    // -- naked_broker_positions / apply_naked_positions: Finding C, generalised for I9 --
    //
    // NOTE ON REGRESSION: `a_broker_position_the_ledger_enumerated_is_not_flagged`
    // (the old test for `unenumerated_broker_positions`) tested exactly the
    // narrow, now-fixed behaviour: it asserted a broker position was left
    // unflagged purely because its instrument id was enumerated, with no
    // regard at all to quantity (target 0 implied, broker qty 10, "not
    // flagged"). That is the I9 bug itself, so that test is replaced below
    // by `a_broker_position_fully_flattened_is_not_flagged` (the correct
    // "really is flat" case) and the dust-tolerance test beneath it (the
    // correct "flat enough to forgive" case) rather than edited in place.

    fn broker_pos(id: &str, qty: &str) -> ResolvedBrokerPosition {
        ResolvedBrokerPosition {
            instrument_id: id.to_string(),
            qty: d(qty),
        }
    }

    fn test_registry() -> contracts::registry::Registry {
        contracts::registry::Registry::load_default().unwrap()
    }

    #[test]
    fn a_broker_position_fully_flattened_is_not_flagged() {
        // Broker truth agrees the position is flat -- nothing to report.
        let registry = test_registry();
        let targets: HashMap<String, Decimal> =
            [("AAPL.US".to_string(), d("10"))].into_iter().collect();
        let broker_positions = vec![broker_pos("AAPL.US", "0")];
        assert!(naked_broker_positions(&registry, &broker_positions, &targets).is_empty());
    }

    #[test]
    fn an_enumerated_crypto_residual_beyond_tolerance_is_flagged() {
        // THE CASE I9 EXISTS FOR (live-verified): the ledger enumerated
        // BTC-USD.X, but its recorded target (0.001) was a fraction of the
        // broker's true pre-close quantity -- the close matched its own
        // (wrong) target perfectly and close_shortfall_message reported
        // nothing, but the broker still holds a large residual. Comparing
        // against BROKER truth, not the ledger's target, is what catches it.
        let registry = test_registry();
        let targets: HashMap<String, Decimal> = [("BTC-USD.X".to_string(), d("0.001"))]
            .into_iter()
            .collect();
        let broker_positions = vec![broker_pos("BTC-USD.X", "0.00299")];
        assert_eq!(
            naked_broker_positions(&registry, &broker_positions, &targets),
            vec!["BTC-USD.X".to_string()]
        );
    }

    #[test]
    fn an_enumerated_crypto_residual_within_dust_tolerance_is_not_flagged() {
        // A legitimate fee-shave dust residual (well inside the ~0.50%
        // relative crypto tolerance AND well under the absolute floor --
        // close::naked_residual_shortfall) must not be reported as naked.
        let registry = test_registry();
        let targets: HashMap<String, Decimal> =
            [("BTC-USD.X".to_string(), d("1.0"))].into_iter().collect();
        let broker_positions = vec![broker_pos("BTC-USD.X", "0.003")];
        assert!(naked_broker_positions(&registry, &broker_positions, &targets).is_empty());
    }

    #[test]
    fn an_enumerated_equity_residual_of_any_size_is_flagged() {
        // Equities get ZERO tolerance (Finding A) -- any leftover broker
        // qty, however small, is reported.
        let registry = test_registry();
        let targets: HashMap<String, Decimal> =
            [("AAPL.US".to_string(), d("10000"))].into_iter().collect();
        let broker_positions = vec![broker_pos("AAPL.US", "0.01")];
        assert_eq!(
            naked_broker_positions(&registry, &broker_positions, &targets),
            vec!["AAPL.US".to_string()]
        );
    }

    // -- I9 Minor Finding 1: the over-counted ledger target can no longer
    // -- hide a material residual behind a flattering ratio.

    #[test]
    fn an_overcounted_ledger_target_no_longer_hides_a_material_crypto_residual() {
        // THE MINOR 1 CASE this branch was found for: a ledger target of 10
        // against a real 0.04 residual is 0.4% -- comfortably under the
        // 0.50% relative crypto tolerance, exactly what a relative-only
        // check (denominated by the ledger's own, here over-counted, target)
        // would have silently forgiven. naked_residual_shortfall's absolute
        // floor must catch this regardless of the flattering ratio.
        let registry = test_registry();
        let targets: HashMap<String, Decimal> =
            [("BTC-USD.X".to_string(), d("10"))].into_iter().collect();
        let broker_positions = vec![broker_pos("BTC-USD.X", "0.04")];
        assert_eq!(
            naked_broker_positions(&registry, &broker_positions, &targets),
            vec!["BTC-USD.X".to_string()]
        );
    }

    #[test]
    fn a_genuine_fee_shave_at_the_observed_real_rate_is_still_not_flagged() {
        // 0.25% is the actual observed rate LESSONS cites (Alpaca's max
        // crypto taker fee) -- the absolute floor must not turn this into a
        // false "unprotected" report; it only raises the bar for residuals
        // that are ALSO absolutely large, not for genuinely tiny dust.
        let registry = test_registry();
        let targets: HashMap<String, Decimal> =
            [("BTC-USD.X".to_string(), d("1.0"))].into_iter().collect();
        let broker_positions = vec![broker_pos("BTC-USD.X", "0.0025")];
        assert!(naked_broker_positions(&registry, &broker_positions, &targets).is_empty());
    }

    #[test]
    fn the_unparseable_qty_parse_fallback_is_flagged_against_a_large_crypto_target() {
        // I9 MINOR 2: broker_positions_resolved falls back to Decimal::ONE
        // when a vendor qty won't parse, explicitly to "fail toward
        // reporting." Simulates that fallback landing against an enumerated
        // target >= 200 -- under the old relative-only tolerance, 1/500 =
        // 0.2% was inside the 0.50% bound and silently forgiven, defeating
        // the fallback's stated intent. The absolute floor fixes it.
        let registry = test_registry();
        let targets: HashMap<String, Decimal> =
            [("BTC-USD.X".to_string(), d("500"))].into_iter().collect();
        let broker_positions = vec![broker_pos("BTC-USD.X", "1")];
        assert_eq!(
            naked_broker_positions(&registry, &broker_positions, &targets),
            vec!["BTC-USD.X".to_string()]
        );
    }

    #[test]
    fn an_instrument_never_enumerated_with_a_broker_position_is_flagged() {
        // THE ORIGINAL FINDING C CASE, regression guard: a fill that landed
        // during/just before the sweep, ahead of reconcile, so
        // db::net_positions never saw it -- must still be flagged, with no
        // dust tolerance applied.
        let registry = test_registry();
        let targets: HashMap<String, Decimal> =
            [("AAPL.US".to_string(), d("10"))].into_iter().collect();
        let broker_positions = vec![broker_pos("AAPL.US", "0"), broker_pos("SOXL.US", "5")];
        assert_eq!(
            naked_broker_positions(&registry, &broker_positions, &targets),
            vec!["SOXL.US".to_string()]
        );
    }

    #[test]
    fn a_short_position_residual_is_flagged() {
        // Broker qty is signed (negative == short); the residual is
        // compared by magnitude regardless of sign.
        let registry = test_registry();
        let targets: HashMap<String, Decimal> =
            [("AAPL.US".to_string(), d("10"))].into_iter().collect();
        let broker_positions = vec![broker_pos("AAPL.US", "-3")];
        assert_eq!(
            naked_broker_positions(&registry, &broker_positions, &targets),
            vec!["AAPL.US".to_string()]
        );
    }

    #[test]
    fn a_zero_qty_broker_position_is_never_flagged_even_if_unenumerated() {
        let registry = test_registry();
        let targets: HashMap<String, Decimal> = HashMap::new();
        let broker_positions = vec![broker_pos("SOXL.US", "0")];
        assert!(naked_broker_positions(&registry, &broker_positions, &targets).is_empty());
    }

    #[test]
    fn an_unresolved_broker_symbol_is_flagged_too_never_silently_dropped() {
        let registry = test_registry();
        let targets: HashMap<String, Decimal> = HashMap::new();
        let broker_positions = vec![broker_pos("unresolved:XYZUSD", "1")];
        assert_eq!(
            naked_broker_positions(&registry, &broker_positions, &targets),
            vec!["unresolved:XYZUSD".to_string()]
        );
    }

    #[test]
    fn apply_naked_positions_adds_one_error_and_one_unprotected_entry_each() {
        let mut report = PanicReport::default();
        apply_naked_positions(&mut report, vec!["SOXL.US".to_string()]);
        assert_eq!(report.unprotected, vec!["SOXL.US".to_string()]);
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].scope, "broker_unreconciled");
        assert_eq!(report.errors[0].instrument_id.as_deref(), Some("SOXL.US"));
    }

    #[test]
    fn apply_naked_positions_does_not_double_push_an_already_unprotected_id() {
        let mut report = PanicReport {
            unprotected: vec!["SOXL.US".to_string()],
            ..Default::default()
        };
        apply_naked_positions(&mut report, vec!["SOXL.US".to_string()]);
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
