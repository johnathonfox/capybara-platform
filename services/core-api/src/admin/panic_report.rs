//! The pure shape of a panic sweep's answer.
//!
//! `admin::panic` produces one [`InstrumentPanic`] per position it touched;
//! this module folds them into the [`PanicReport`] that becomes the HTTP body
//! and the `admin_actions` audit row. No I/O, no clock, no broker — so the rule
//! that decides *which instruments an operator is told are naked* is a unit
//! test, not something inferred from a live sweep.
//!
//! A sibling of the two folds this module already has —
//! `flatten::fold` and `cancel::summarize` — and deliberately a third one
//! rather than a reuse of either, because it is the only one that can answer
//! the question that matters here: which instruments did we strip protection
//! from and then fail to close?
//!
//! # `unprotected` is conservative on purpose
//!
//! An instrument lands in [`PanicReport::unprotected`] whenever its close
//! failed, whatever its cancel step found:
//!
//! - Cancel killed real bracket/OCO legs, close failed → genuinely naked.
//! - Cancel found nothing, close failed → the position was *already* naked;
//!   saying so is still true and still actionable.
//! - Cancel itself errored, close failed → we do not know what is resting, so
//!   we must not imply safety.
//!
//! Over-reporting costs an operator a glance. Under-reporting costs them a stop
//! they believe exists. That asymmetry is the whole design (CLAUDE.md
//! principle #6).
//!
//! # This is not the only source of `unprotected`
//!
//! [`fold_panic`] only ever sees what happened during the per-instrument
//! cancel-then-close loop — a close that failed outright, or one that
//! succeeded but fell short of its own ledger-known target
//! (`InstrumentPanic::close_shortfall`). It has no way to see a real broker
//! position the ledger never enumerated at all, or one it under-counted, so
//! it cannot by itself guarantee `unprotected`'s completeness. That
//! guarantee comes from `admin::panic::panic_all` folding in a SECOND,
//! independent source after this one: `admin::panic::naked_broker_positions`
//! reads broker truth directly (after the full sweep AND its post-sweep
//! mop-up) and reports ANY position still open beyond an asset-class-aware
//! dust tolerance, whether or not the ledger ever knew about it. Read
//! `admin::panic`'s module doc for that half of the picture.

use super::cancel::CanceledItem;
use super::flatten::{ErrorItem, FlattenedItem};

/// What happened to one instrument during a panic sweep: what its scoped
/// cancel did, and whether its close succeeded.
#[derive(Debug, Clone, PartialEq)]
pub struct InstrumentPanic {
    pub instrument_id: String,
    /// Broker order ids this instrument's **scoped** cancel actually cancelled.
    /// Only real cancellations, so the audit row never over-reports.
    pub canceled_order_ids: Vec<String>,
    /// Set when the cancel step could not fully complete: the open-orders
    /// listing failed, the instrument did not resolve, or one or more
    /// individual cancels were refused.
    pub cancel_error: Option<String>,
    /// The close outcome. `Err` means this position may now be **unprotected**.
    pub close: Result<FlattenedItem, String>,
    /// Set when `close` is `Ok` but the quantity actually submitted fell
    /// materially short of the full `net_qty` the sweep intended to close —
    /// see `submit::close::partial_close_shortfall`. A `close` reporting
    /// success is not proof the position is flat: `close::closeable_side_qty`
    /// clamps a long's sell to `min(ledger, available)`, and Alpaca's cancel
    /// is accepted at `204` but releases held quantity through
    /// `pending_cancel` asynchronously, so `available` can legitimately be
    /// far short of the ledger even right after a clean cancel. `None` when
    /// there is no material gap (including every case where `close` itself
    /// is `Err`, which is already `unprotected` via that arm).
    pub close_shortfall: Option<String>,
}

/// The folded answer. `unprotected` carries instrument ids only — the reason
/// for each is in `errors` under the same `instrument_id`, and duplicating it
/// would create two places to keep in sync.
#[derive(Debug, Default, PartialEq)]
pub struct PanicReport {
    pub canceled: Vec<CanceledItem>,
    pub flattened: Vec<FlattenedItem>,
    pub errors: Vec<ErrorItem>,
    /// The loud one: this sweep could not close it AND broker truth says a
    /// position is really there, or the broker holds one the sweep never
    /// reached. Money may be exposed right now.
    pub unprotected: Vec<String>,
    /// A close this sweep could not perform, which a **successful** broker read
    /// then positively confirmed the broker does not hold. Reported for
    /// transparency, not as danger — see [`confirm_against_broker`].
    pub confirmed_flat: Vec<String>,
    /// A close this sweep could not perform, and which nothing could confirm
    /// either way because the broker read itself failed. Not safe, and not
    /// proven dangerous — see [`mark_unconfirmable`].
    pub unconfirmed: Vec<String>,
}

/// Partition per-instrument outcomes into the report shape, preserving sweep
/// order throughout so the response reads in the order the sweep ran.
///
/// A material `close_shortfall` is folded in ADDITION to a successful
/// `close` — the partial fill still counts as `flattened` (something really
/// was submitted), but the instrument is also filed under `unprotected`
/// (under its own `"flatten_shortfall"` scope, distinct from a total close
/// failure's `"flatten"`), because the remainder of the position has no
/// broker-held stop. `close_shortfall` is only ever set when `close` is
/// `Ok` (see [`InstrumentPanic::close_shortfall`]'s doc), so this never
/// double-pushes an instrument into `unprotected`.
pub fn fold_panic(outcomes: Vec<InstrumentPanic>) -> PanicReport {
    let mut report = PanicReport::default();
    for outcome in outcomes {
        let instrument_id = outcome.instrument_id;
        for broker_order_id in outcome.canceled_order_ids {
            report.canceled.push(CanceledItem {
                broker_order_id,
                status: "canceled".to_string(),
            });
        }
        if let Some(error) = outcome.cancel_error {
            report.errors.push(ErrorItem {
                scope: "cancel".to_string(),
                instrument_id: Some(instrument_id.clone()),
                error,
            });
        }
        match outcome.close {
            Ok(item) => report.flattened.push(item),
            Err(error) => {
                report.errors.push(ErrorItem {
                    scope: "flatten".to_string(),
                    instrument_id: Some(instrument_id.clone()),
                    error,
                });
                report.unprotected.push(instrument_id.clone());
            }
        }
        if let Some(shortfall_error) = outcome.close_shortfall {
            report.errors.push(ErrorItem {
                scope: "flatten_shortfall".to_string(),
                instrument_id: Some(instrument_id.clone()),
                error: shortfall_error,
            });
            report.unprotected.push(instrument_id);
        }
    }
    report
}

/// Reclassify close-failure entries against a **successful** broker-truth read.
///
/// `broker_held` is every instrument id the broker actually reports a position
/// in. Anything currently in `unprotected` that the broker does NOT hold moves
/// to `confirmed_flat`; everything else stays put.
///
/// # Why this is not the inference this codebase refuses to make
///
/// The standing rule is that absence of evidence is not evidence of absence —
/// it is why `unprotected` is populated from *any* close error. This does not
/// break that rule, because the input is not an absence. It is a successful
/// read from the authoritative source positively stating the position is not
/// there. Call this only on the `Ok` arm of the broker read; the `Err` arm is
/// [`mark_unconfirmable`], and conflating the two is exactly the bug.
///
/// # Why the error string alone is never enough
///
/// The obvious cheaper fix is to treat a `nothing closeable` refusal as safe.
/// It is not: measured live on 2026-08-05, a resting crypto stop drives the
/// broker's `qty_available` to zero, so `nothing closeable` also describes a
/// real position that something is holding. Only the position read can tell
/// those apart, which is why this takes broker state rather than the message.
///
/// The case this exists for (`B5-BL9`): a fee-shaved crypto round trip leaves
/// ledger dust the broker does not hold, the close refuses with `nothing
/// closeable`, and the screen's loudest alarm fires with nothing behind it —
/// routinely, in ordinary operation, until an operator learns to skim past the
/// one alarm that must never be skimmed.
///
/// The `errors` entries are deliberately left in place: the operator should
/// still see that a close was refused. What changes is whether that refusal is
/// presented as money currently at risk.
pub fn confirm_against_broker(report: &mut PanicReport, broker_held: &[String]) {
    let (still_open, confirmed): (Vec<String>, Vec<String>) = report
        .unprotected
        .drain(..)
        .partition(|id| broker_held.iter().any(|h| h == id));
    report.unprotected = still_open;
    for id in confirmed {
        if !report.confirmed_flat.contains(&id) {
            report.confirmed_flat.push(id);
        }
    }
}

/// Move everything still in `unprotected` to `unconfirmed`, because the
/// confirming broker read could not be taken at all.
///
/// The honest third state. Folding these into `unprotected` would claim the
/// broker told us something it never said; folding them into `confirmed_flat`
/// would be the B5 Critical again, where an empty list carrying errors was
/// rendered as a green safety claim. Neither is true, so neither is reported.
///
/// Call this ONLY on the `Err` arm of the broker read.
pub fn mark_unconfirmable(report: &mut PanicReport) {
    for id in report.unprotected.drain(..) {
        if !report.unconfirmed.contains(&id) {
            report.unconfirmed.push(id);
        }
    }
}

#[cfg(test)]
mod confirm_tests {
    use super::*;

    fn report_with_unprotected(ids: &[&str]) -> PanicReport {
        PanicReport {
            unprotected: ids.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    /// B5-BL9 itself. Ledger dust the broker does not hold: the close refuses,
    /// but a successful position read positively says there is nothing there.
    /// That must stop being the screen's loudest alarm.
    #[test]
    fn a_close_failure_the_broker_does_not_hold_is_confirmed_flat() {
        let mut r = report_with_unprotected(&["BTC-USD.X"]);
        confirm_against_broker(&mut r, &[]);
        assert!(r.unprotected.is_empty(), "no longer an alarm");
        assert_eq!(r.confirmed_flat, vec!["BTC-USD.X".to_string()]);
        assert!(r.unconfirmed.is_empty());
    }

    /// The safety half, and the reason this takes broker STATE rather than the
    /// error string: `nothing closeable` also describes a real position that a
    /// resting stop is holding (measured live 2026-08-05). When the broker says
    /// it holds the position, the alarm must survive.
    #[test]
    fn a_close_failure_the_broker_does_hold_stays_unprotected() {
        let mut r = report_with_unprotected(&["BTC-USD.X", "AAPL.US"]);
        confirm_against_broker(&mut r, &["BTC-USD.X".to_string()]);
        assert_eq!(r.unprotected, vec!["BTC-USD.X".to_string()]);
        assert_eq!(r.confirmed_flat, vec!["AAPL.US".to_string()]);
    }

    /// The third state. A read that never happened proves nothing in either
    /// direction, so it must not be reported as either.
    #[test]
    fn a_failed_broker_read_is_unconfirmed_not_flat_and_not_unprotected() {
        let mut r = report_with_unprotected(&["BTC-USD.X"]);
        mark_unconfirmable(&mut r);
        assert!(
            r.unprotected.is_empty(),
            "we cannot claim the broker said so"
        );
        assert!(
            r.confirmed_flat.is_empty(),
            "and we certainly cannot call it safe -- that is the B5 Critical"
        );
        assert_eq!(r.unconfirmed, vec!["BTC-USD.X".to_string()]);
    }

    /// Sweep order is preserved throughout the report; reclassifying must not
    /// scramble it, or the response stops reading in the order the sweep ran.
    #[test]
    fn order_is_preserved_across_reclassification() {
        let mut r = report_with_unprotected(&["a", "b", "c", "d"]);
        confirm_against_broker(&mut r, &["b".to_string(), "d".to_string()]);
        assert_eq!(r.unprotected, vec!["b".to_string(), "d".to_string()]);
        assert_eq!(r.confirmed_flat, vec!["a".to_string(), "c".to_string()]);
    }

    /// Running the confirmation twice must not duplicate or resurrect anything
    /// -- the sweep folds a broker read in more than once.
    #[test]
    fn reclassifying_twice_is_idempotent() {
        let mut r = report_with_unprotected(&["BTC-USD.X"]);
        confirm_against_broker(&mut r, &[]);
        confirm_against_broker(&mut r, &[]);
        assert_eq!(r.confirmed_flat, vec!["BTC-USD.X".to_string()]);
        assert!(r.unprotected.is_empty());
    }

    /// An instrument the broker positively holds must never end up in
    /// `confirmed_flat` by any route, including a later unconfirmable read.
    #[test]
    fn a_held_position_is_never_reported_as_flat() {
        let mut r = report_with_unprotected(&["BTC-USD.X"]);
        confirm_against_broker(&mut r, &["BTC-USD.X".to_string()]);
        mark_unconfirmable(&mut r);
        assert!(r.confirmed_flat.is_empty());
        assert_eq!(r.unconfirmed, vec!["BTC-USD.X".to_string()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flattened(instrument_id: &str) -> FlattenedItem {
        FlattenedItem {
            instrument_id: instrument_id.to_string(),
            qty: "10".to_string(),
            status: "submitted".to_string(),
            broker_order_id: Some("b1".to_string()),
        }
    }

    fn clean_close(instrument_id: &str, canceled: &[&str]) -> InstrumentPanic {
        InstrumentPanic {
            instrument_id: instrument_id.to_string(),
            canceled_order_ids: canceled.iter().map(|s| s.to_string()).collect(),
            cancel_error: None,
            close: Ok(flattened(instrument_id)),
            close_shortfall: None,
        }
    }

    #[test]
    fn a_clean_sweep_reports_nothing_unprotected() {
        let report = fold_panic(vec![
            clean_close("AAPL.US", &["o1", "o2"]),
            clean_close("BTC-USD.X", &["o3"]),
        ]);
        assert_eq!(report.canceled.len(), 3);
        assert_eq!(report.canceled[0].broker_order_id, "o1");
        assert_eq!(report.canceled[0].status, "canceled");
        assert_eq!(report.flattened.len(), 2);
        assert!(report.errors.is_empty());
        assert!(
            report.unprotected.is_empty(),
            "every close succeeded, so nothing is naked"
        );
    }

    #[test]
    fn a_failed_close_names_the_instrument_as_unprotected() {
        // THE CASE THIS WHOLE PLAN EXISTS FOR. We cancelled AAPL's protective
        // legs and then could not close it. The operator has to be told which
        // symbol is sitting there with no stop.
        let report = fold_panic(vec![
            InstrumentPanic {
                instrument_id: "AAPL.US".to_string(),
                canceled_order_ids: vec!["o1".to_string()],
                cancel_error: None,
                close: Err("submit rejected (422): not_shortable".to_string()),
                close_shortfall: None,
            },
            clean_close("BTC-USD.X", &["o2"]),
        ]);
        assert_eq!(report.unprotected, vec!["AAPL.US".to_string()]);
        assert_eq!(report.flattened.len(), 1);
        assert_eq!(report.flattened[0].instrument_id, "BTC-USD.X");
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].scope, "flatten");
        assert_eq!(report.errors[0].instrument_id.as_deref(), Some("AAPL.US"));
        assert!(report.errors[0].error.contains("not_shortable"));
    }

    #[test]
    fn a_failed_close_is_unprotected_even_when_the_cancel_found_no_orders() {
        // Conservative on purpose: zero cancelled orders means the position was
        // ALREADY unprotected. Saying so is still true, and still the fact the
        // operator needs.
        let report = fold_panic(vec![InstrumentPanic {
            instrument_id: "SOXL.US".to_string(),
            canceled_order_ids: Vec::new(),
            cancel_error: None,
            close: Err("nothing closeable".to_string()),
            close_shortfall: None,
        }]);
        assert_eq!(report.unprotected, vec!["SOXL.US".to_string()]);
        assert!(report.canceled.is_empty());
    }

    #[test]
    fn a_cancel_error_is_reported_against_its_instrument_not_the_account() {
        // The old account-wide cancel could only ever emit instrument_id: None.
        // Per-instrument sequencing means every cancel failure has a symbol,
        // and an operator reading errors[] can act on it.
        let report = fold_panic(vec![InstrumentPanic {
            instrument_id: "ETH-USD.X".to_string(),
            canceled_order_ids: Vec::new(),
            cancel_error: Some("list_open_orders_for_symbol: alpaca returned 500: x".to_string()),
            close: Ok(flattened("ETH-USD.X")),
            close_shortfall: None,
        }]);
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].scope, "cancel");
        assert_eq!(report.errors[0].instrument_id.as_deref(), Some("ETH-USD.X"));
        assert!(
            report.unprotected.is_empty(),
            "the close still succeeded, so the position is flat, not naked"
        );
    }

    #[test]
    fn a_partial_cancel_followed_by_a_successful_close_is_not_unprotected() {
        // Regression guard: someone "fixing" fold_panic to consult
        // cancel_error when deciding `unprotected` would flip this case wrong.
        // The rule is close-outcome-only (see this module's doc) -- a partial
        // cancel that still let the close succeed leaves the position flat,
        // not naked, even though canceled_order_ids is non-empty AND
        // cancel_error is Some.
        let report = fold_panic(vec![InstrumentPanic {
            instrument_id: "AAPL.US".to_string(),
            canceled_order_ids: vec!["o1".to_string()],
            cancel_error: Some("1 of 2 scoped cancels failed on AAPL".to_string()),
            close: Ok(flattened("AAPL.US")),
            close_shortfall: None,
        }]);
        assert_eq!(report.canceled.len(), 1);
        assert_eq!(report.canceled[0].broker_order_id, "o1");
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].scope, "cancel");
        assert_eq!(report.flattened.len(), 1);
        assert!(
            report.unprotected.is_empty(),
            "the close succeeded, so the position is flat despite the partial cancel"
        );
    }

    #[test]
    fn a_cancel_error_and_a_failed_close_produce_two_errors_and_one_unprotected() {
        let report = fold_panic(vec![InstrumentPanic {
            instrument_id: "AAPL.US".to_string(),
            canceled_order_ids: vec!["o1".to_string()],
            cancel_error: Some("1 of 2 scoped cancels failed on AAPL".to_string()),
            close: Err("submit rejected (502): place_order".to_string()),
            close_shortfall: None,
        }]);
        assert_eq!(report.errors.len(), 2);
        assert_eq!(report.errors[0].scope, "cancel");
        assert_eq!(report.errors[1].scope, "flatten");
        // The cancel partially succeeded, so the ids it DID kill are still
        // reported -- the audit row must not under-report real cancellations.
        assert_eq!(report.canceled.len(), 1);
        assert_eq!(report.unprotected, vec!["AAPL.US".to_string()]);
    }

    #[test]
    fn unprotected_preserves_sweep_order_and_does_not_deduplicate_across_instruments() {
        let report = fold_panic(vec![
            InstrumentPanic {
                instrument_id: "AAPL.US".to_string(),
                canceled_order_ids: Vec::new(),
                cancel_error: None,
                close: Err("a".to_string()),
                close_shortfall: None,
            },
            clean_close("BTC-USD.X", &[]),
            InstrumentPanic {
                instrument_id: "SOXL.US".to_string(),
                canceled_order_ids: Vec::new(),
                cancel_error: None,
                close: Err("b".to_string()),
                close_shortfall: None,
            },
        ]);
        assert_eq!(
            report.unprotected,
            vec!["AAPL.US".to_string(), "SOXL.US".to_string()]
        );
    }

    #[test]
    fn an_empty_sweep_folds_to_an_empty_report() {
        assert_eq!(fold_panic(Vec::new()), PanicReport::default());
    }

    // --- close_shortfall: Finding 1, a partial close is not a clean success ---

    #[test]
    fn a_close_success_with_a_material_shortfall_is_still_unprotected() {
        // THE CASE FINDING 1 EXISTS FOR. The close submitted an order (so it
        // still counts as `flattened`), but it did not close the full
        // position -- the remainder has no broker-held stop, so the
        // instrument must land in `unprotected` too, under a scope distinct
        // from a total close failure.
        let report = fold_panic(vec![InstrumentPanic {
            instrument_id: "AAPL.US".to_string(),
            canceled_order_ids: vec!["o1".to_string()],
            cancel_error: None,
            close: Ok(flattened("AAPL.US")),
            close_shortfall: Some("close submitted only 3 of 10 (short 7)".to_string()),
        }]);
        assert_eq!(
            report.flattened.len(),
            1,
            "the partial close itself still happened and must still be reported"
        );
        assert_eq!(report.unprotected, vec!["AAPL.US".to_string()]);
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].scope, "flatten_shortfall");
        assert_ne!(
            report.errors[0].scope, "flatten",
            "a shortfall must not be confused with a total close failure"
        );
        assert_eq!(report.errors[0].instrument_id.as_deref(), Some("AAPL.US"));
        assert!(report.errors[0].error.contains("3"));
        assert!(report.errors[0].error.contains("10"));
    }

    #[test]
    fn a_close_success_with_no_shortfall_is_not_unprotected() {
        let report = fold_panic(vec![clean_close("AAPL.US", &["o1"])]);
        assert!(report.unprotected.is_empty());
        assert!(report.errors.is_empty());
    }

    #[test]
    fn a_shortfall_on_top_of_a_cancel_error_produces_two_errors_and_one_unprotected() {
        // Both the cancel and the close-sizing can carry a problem for the
        // same instrument at once. It must still land in `unprotected` only
        // ONCE -- fold_panic must not double-push.
        let report = fold_panic(vec![InstrumentPanic {
            instrument_id: "AAPL.US".to_string(),
            canceled_order_ids: Vec::new(),
            cancel_error: Some("1 of 2 scoped cancels failed on AAPL".to_string()),
            close: Ok(flattened("AAPL.US")),
            close_shortfall: Some("close submitted only 3 of 10 (short 7)".to_string()),
        }]);
        assert_eq!(report.errors.len(), 2);
        assert_eq!(report.errors[0].scope, "cancel");
        assert_eq!(report.errors[1].scope, "flatten_shortfall");
        assert_eq!(
            report.unprotected,
            vec!["AAPL.US".to_string()],
            "one instrument, one unprotected entry -- never double-pushed"
        );
    }
}
