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
}

/// The folded answer. `unprotected` carries instrument ids only — the reason
/// for each is in `errors` under the same `instrument_id`, and duplicating it
/// would create two places to keep in sync.
#[derive(Debug, Default, PartialEq)]
pub struct PanicReport {
    pub canceled: Vec<CanceledItem>,
    pub flattened: Vec<FlattenedItem>,
    pub errors: Vec<ErrorItem>,
    pub unprotected: Vec<String>,
}

/// Partition per-instrument outcomes into the report shape, preserving sweep
/// order throughout so the response reads in the order the sweep ran.
pub fn fold_panic(outcomes: Vec<InstrumentPanic>) -> PanicReport {
    let mut report = PanicReport::default();
    for outcome in outcomes {
        for broker_order_id in outcome.canceled_order_ids {
            report.canceled.push(CanceledItem {
                broker_order_id,
                status: "canceled".to_string(),
            });
        }
        if let Some(error) = outcome.cancel_error {
            report.errors.push(ErrorItem {
                scope: "cancel".to_string(),
                instrument_id: Some(outcome.instrument_id.clone()),
                error,
            });
        }
        match outcome.close {
            Ok(item) => report.flattened.push(item),
            Err(error) => {
                report.errors.push(ErrorItem {
                    scope: "flatten".to_string(),
                    instrument_id: Some(outcome.instrument_id.clone()),
                    error,
                });
                report.unprotected.push(outcome.instrument_id);
            }
        }
    }
    report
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
            },
            clean_close("BTC-USD.X", &[]),
            InstrumentPanic {
                instrument_id: "SOXL.US".to_string(),
                canceled_order_ids: Vec::new(),
                cancel_error: None,
                close: Err("b".to_string()),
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
}
