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
//! # Post-sweep account-wide mop-up
//!
//! `panic_all` enumerates `db::net_positions`, so an instrument with a
//! **zero** net position is never touched by the per-instrument loop above —
//! including a resting, unfilled entry limit on it. Left alone, that order
//! can fill seconds after a "successful" panic and open a brand-new
//! position with no bracket ever placed. After the per-instrument sweep
//! completes, `panic_all` therefore also runs `cancel::cancel_all` (the
//! account-wide `DELETE /v2/orders`) to catch exactly that.
//!
//! This is safe in that position ONLY: after the sweep, never before. Read
//! the call site's comment before touching the order.

use rust_decimal::Decimal;
use std::str::FromStr;

use crate::submit::cancel_scope::{self, CancelTally};
use crate::submit::close;
use crate::submit::{db, SubmitState};

use super::cancel;
use super::flatten::{self, ErrorItem, FlattenedItem};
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
fn close_shortfall_message(net_qty: Decimal, item: &FlattenedItem) -> Option<String> {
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
    let gap = close::partial_close_shortfall(target_qty, submitted_qty)?;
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
        Ok(item) => close_shortfall_message(net_qty, item),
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

    // Account-wide mop-up: catches a resting ENTRY order on an instrument
    // that had NO net position, and so was never touched by the
    // per-instrument loop above (`db::net_positions` only enumerates
    // non-zero nets). Left alone, that order can fill after this sweep
    // answers success and open a brand-new, un-bracketed position.
    //
    // MUST run strictly AFTER the per-instrument sweep above -- never
    // before. Moving it earlier is exactly the bug this whole branch
    // removes: an account-wide cancel strips every position's broker-held
    // bracket/OCO protection before any of them have been closed. Run here,
    // it is safe, because by this point the per-instrument sweep has
    // already closed every position it could and named every one it could
    // not in `report.unprotected` -- so any instrument this mop-up cancel
    // still touches either has no position at all, or already appears in
    // `unprotected` on its own account. Do not "tidy" this back above the
    // loop.
    tracing::info!("panic: per-instrument sweep complete, mopping up any remaining account-wide resting orders");
    let (extra_canceled, extra_cancel_errors) = cancel::cancel_all(&st.client).await;
    tracing::info!(
        canceled = extra_canceled.len(),
        errors = extra_cancel_errors.len(),
        "panic: account-wide mop-up complete"
    );
    report.canceled.extend(extra_canceled);
    report.errors.extend(extra_cancel_errors);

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
            close_shortfall_message(d("10"), &flattened_item("10")),
            None
        );
    }

    #[test]
    fn a_fee_shave_dust_close_has_no_shortfall_message() {
        assert_eq!(
            close_shortfall_message(d("1.0"), &flattened_item("0.997")),
            None
        );
    }

    #[test]
    fn a_material_shortfall_produces_a_message_naming_both_quantities() {
        let msg = close_shortfall_message(d("10"), &flattened_item("3"))
            .expect("a material gap must be reported");
        assert!(msg.contains('3'), "{msg}");
        assert!(msg.contains("10"), "{msg}");
        assert!(msg.to_lowercase().contains("stop"), "{msg}");
    }

    #[test]
    fn a_short_covers_full_abs_net_qty_has_no_shortfall_message() {
        // Short covers are unclamped by close::closeable_side_qty -- the
        // submitted qty always equals abs(net_qty), so this is unaffected by
        // the dust tolerance the same way a long's exact match is.
        assert_eq!(close_shortfall_message(d("-3"), &flattened_item("3")), None);
    }

    #[test]
    fn an_unparseable_submitted_qty_is_reported_rather_than_trusted() {
        // Unreachable in production (our own Decimal::to_string() output),
        // but if it ever happened, failing closed is the only acceptable
        // behavior -- silently trusting an unconfirmed close would violate
        // the branch's central invariant.
        let msg = close_shortfall_message(d("10"), &flattened_item("not-a-decimal"))
            .expect("an unparseable qty must not be silently trusted");
        assert!(msg.to_lowercase().contains("unconfirmed"), "{msg}");
    }
}
