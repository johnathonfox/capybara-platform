//! The pure state machine behind the positions panel's per-row **Close** and
//! **Cancel-open-orders** affordances. No rsx, no signals, no I/O — every rule
//! that decides whether a real broker call fires is a unit-tested function
//! here, not an inference from a rendered page.
//!
//! **One armed row, owned by the panel.** [`ActionPhase`] is a single value the
//! screen owns, never per-row state. That is what makes "only one row can be
//! armed" true by construction, and it is why a re-sort cannot reattach an arm
//! to a different position: the arm names its instrument, and a row renders its
//! confirm UI only when that name matches.
//!
//! **The idempotency key is minted when a Close is ARMED, not when it is
//! confirmed** (finding B4-C1). A retry after an unknown outcome must reuse the
//! same key so core-api's `ON CONFLICT (client_order_id) DO NOTHING` dedup
//! fires; minting per click is exactly the bug. Cancel-open-orders mints
//! nothing — it places no order, so there is no dedup to key.
//!
//! **A confirm is refused when the ledger quantity moved.** Rows re-render live
//! from the websocket, so the number beside the button can change between
//! arming and confirming. Confirming against a number the operator never
//! reviewed is a different trade. Compared as `Decimal`, never as a string, so
//! `"10"` and `"10.00"` are the same position — the same rule
//! `crate::trading::positions` applies to every zero and equality decision.

use std::str::FromStr;

use rust_decimal::Decimal;

/// Which mutating affordance a row offers. Both act account-wide on a
/// single-operator platform (CLAUDE.md #9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowAction {
    /// `POST /positions/{id}/close` — places a real market order.
    Close,
    /// `POST /positions/{id}/cancel-orders` — cancels that instrument's resting
    /// orders. Places nothing.
    CancelOrders,
}

impl RowAction {
    /// Whether this action places an order, and therefore needs a
    /// caller-minted idempotency key.
    fn places_an_order(self) -> bool {
        matches!(self, RowAction::Close)
    }
}

/// A row the operator has armed but not yet confirmed. Carries everything the
/// confirm will send, snapshotted at arm time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Armed {
    pub instrument_id: String,
    pub action: RowAction,
    /// The idempotency key for a [`RowAction::Close`], minted here so a retry
    /// reuses it. **Empty** for [`RowAction::CancelOrders`], which places no
    /// order.
    pub client_order_id: String,
    /// The ledger quantity displayed when the row was armed — the number the
    /// operator actually reviewed, and the one `POST /positions/{id}/close`
    /// will act on (spec finding I3).
    pub ledger_qty: String,
}

/// What the operator's action ultimately did. Rendered beside the row and never
/// auto-dismissed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionOutcome {
    /// Succeeded and needs no further operator attention.
    Done,
    /// Succeeded, but with something the operator must read (a partial cancel,
    /// a duplicate, a broker refusal). `code` is a stable identifier, never an
    /// interpolated server error string.
    Attention { code: String, detail: String },
    /// Failed, or its fate is unknown. Retryable with the same key.
    Failed { code: String, detail: String },
}

/// The panel's single action phase.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ActionPhase {
    /// Nothing armed.
    #[default]
    Idle,
    /// One row armed, awaiting confirm or disarm.
    Armed(Armed),
    /// A broker call is in flight for this row. No other row may be armed and
    /// this one may not be re-confirmed.
    InFlight(Armed),
    /// The call finished. The outcome stays on screen until the operator arms
    /// something else.
    Settled {
        instrument_id: String,
        action: RowAction,
        outcome: ActionOutcome,
    },
}

impl ActionPhase {
    /// The row currently armed or in flight, if any. The panel uses this to
    /// decide which row renders its confirm UI.
    pub fn active(&self) -> Option<&Armed> {
        match self {
            ActionPhase::Armed(a) | ActionPhase::InFlight(a) => Some(a),
            _ => None,
        }
    }

    /// True while a broker call is outstanding. Every control on the panel is
    /// disabled on this.
    pub fn is_in_flight(&self) -> bool {
        matches!(self, ActionPhase::InFlight(_))
    }
}

/// Result of [`arm`].
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArmOutcome {
    Armed,
    /// Refused: a call is in flight. Arming would strand the response.
    RefusedInFlight,
}

/// Result of [`disarm`].
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisarmOutcome {
    Disarmed,
    /// Refused: a call is in flight, and there is nothing to cancel
    /// client-side once the broker has the request.
    RefusedInFlight,
}

/// Result of [`settle`].
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettleOutcome {
    Settled,
    /// The response did not belong to the call in flight — a late response
    /// from a superseded action. Dropped without touching the phase.
    Ignored,
}

/// Arm a row. Replaces any existing arm, so only one row is ever armed.
///
/// Mints the idempotency key for a [`RowAction::Close`]. Refuses while a call
/// is in flight.
pub fn arm(
    phase: &mut ActionPhase,
    instrument_id: &str,
    action: RowAction,
    ledger_qty: &str,
) -> ArmOutcome {
    if phase.is_in_flight() {
        return ArmOutcome::RefusedInFlight;
    }
    let client_order_id = if action.places_an_order() {
        crate::order::id::new_client_order_id()
    } else {
        String::new()
    };
    *phase = ActionPhase::Armed(Armed {
        instrument_id: instrument_id.to_string(),
        action,
        client_order_id,
        ledger_qty: ledger_qty.to_string(),
    });
    ArmOutcome::Armed
}

/// Disarm, discarding the minted key. Refuses while a call is in flight.
pub fn disarm(phase: &mut ActionPhase) -> DisarmOutcome {
    if phase.is_in_flight() {
        return DisarmOutcome::RefusedInFlight;
    }
    *phase = ActionPhase::Idle;
    DisarmOutcome::Disarmed
}

/// Confirm the armed row: the synchronous, atomic guard that moves the phase to
/// [`ActionPhase::InFlight`] and hands back the snapshot to send.
///
/// **Must be the first statement of the confirm handler**, before any `.await`
/// or `spawn` — Dioxus polls an async handler once synchronously
/// (`dioxus-core-0.7.9/src/events.rs:336-348`) and a signal write lands
/// immediately (`dioxus-signals-0.7.9/src/signal.rs:440`), so a second
/// same-frame confirm really does observe `InFlight` and is refused.
///
/// Returns `None` — and **disarms** — when the row is not armed, when a call is
/// already in flight, or when `current_ledger_qty` no longer matches the
/// quantity the operator armed against. Send the returned [`Armed`]; never
/// re-read the row.
pub fn begin(phase: &mut ActionPhase, current_ledger_qty: &str) -> Option<Armed> {
    let ActionPhase::Armed(armed) = phase else {
        return None;
    };
    if !same_quantity(&armed.ledger_qty, current_ledger_qty) {
        // The number moved out from under the operator. Refuse and disarm so
        // they must look at the new figure before acting on it.
        *phase = ActionPhase::Idle;
        return None;
    }
    let armed = armed.clone();
    *phase = ActionPhase::InFlight(armed.clone());
    Some(armed)
}

/// Record the outcome of the in-flight call, **matched on the key actually
/// sent**. A response whose key is not the one in flight is a late response
/// from a superseded action and is dropped without touching the phase.
///
/// For a [`RowAction::CancelOrders`] the key is the empty string (nothing is
/// minted), which still matches correctly because only one call is ever in
/// flight.
pub fn settle(phase: &mut ActionPhase, sent_key: &str, outcome: ActionOutcome) -> SettleOutcome {
    let ActionPhase::InFlight(armed) = phase else {
        return SettleOutcome::Ignored;
    };
    if armed.client_order_id != sent_key {
        return SettleOutcome::Ignored;
    }
    *phase = ActionPhase::Settled {
        instrument_id: armed.instrument_id.clone(),
        action: armed.action,
        outcome,
    };
    SettleOutcome::Settled
}

/// Whether two wire quantities denote the same position. Compared as
/// `Decimal`, so `"10"` and `"10.00"` agree.
///
/// Two values that cannot both be parsed fall back to an exact string compare:
/// an unreadable quantity is *unknown*, and treating unknown-vs-unknown as
/// "changed" would refuse every confirm on a row whose figure we cannot read,
/// while treating it as "same" would let a genuinely different unreadable value
/// through. Exact equality is the only defensible answer for that case.
fn same_quantity(armed: &str, current: &str) -> bool {
    match (
        Decimal::from_str(armed.trim()),
        Decimal::from_str(current.trim()),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => armed == current,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn armed_close(phase: &mut ActionPhase) -> String {
        let out = arm(phase, "AAPL.US", RowAction::Close, "10");
        assert_eq!(out, ArmOutcome::Armed);
        match phase {
            ActionPhase::Armed(a) => a.client_order_id.clone(),
            other => panic!("expected Armed, got {other:?}"),
        }
    }

    #[test]
    fn arming_a_row_mints_an_idempotency_key_once() {
        let mut phase = ActionPhase::Idle;
        let key = armed_close(&mut phase);
        assert!(
            key.starts_with("capy-"),
            "close must carry a client-minted key: {key}"
        );
    }

    #[test]
    fn confirming_reuses_the_key_minted_at_arm_time() {
        // Finding B4-C1: minting at confirm would produce a NEW key per
        // click, so a retry after an unknown outcome would place a SECOND
        // live order.
        let mut phase = ActionPhase::Idle;
        let armed_key = armed_close(&mut phase);
        let sent = begin(&mut phase, "10").expect("begin must accept an unchanged row");
        assert_eq!(sent.client_order_id, armed_key);
    }

    #[test]
    fn arming_a_second_row_replaces_the_first_so_only_one_is_ever_armed() {
        // The spec's requirement: a single arm at the panel, not per-row
        // state, so a re-sort cannot leave a stale armed row behind.
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        assert_eq!(
            arm(&mut phase, "BTC-USD.X", RowAction::Close, "0.5"),
            ArmOutcome::Armed
        );
        match &phase {
            ActionPhase::Armed(a) => assert_eq!(a.instrument_id, "BTC-USD.X"),
            other => panic!("expected Armed, got {other:?}"),
        }
    }

    #[test]
    fn the_two_actions_on_one_instrument_are_distinct_arms() {
        let mut phase = ActionPhase::Idle;
        let _ = arm(&mut phase, "AAPL.US", RowAction::Close, "10");
        let _ = arm(&mut phase, "AAPL.US", RowAction::CancelOrders, "10");
        match &phase {
            ActionPhase::Armed(a) => assert_eq!(a.action, RowAction::CancelOrders),
            other => panic!("expected Armed, got {other:?}"),
        }
    }

    #[test]
    fn begin_refuses_when_the_ledger_quantity_changed_since_arming() {
        // Rows re-render live from the websocket. Confirming against a
        // number the operator never reviewed is a different trade -- refuse,
        // and disarm so they must look again.
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        assert!(
            begin(&mut phase, "12").is_none(),
            "a changed ledger qty must refuse the confirm"
        );
        assert_eq!(phase, ActionPhase::Idle);
    }

    #[test]
    fn a_ledger_quantity_that_differs_only_in_scale_is_not_a_change() {
        // "10" and "10.00" are the same position. A string compare here
        // would refuse every crypto confirm -- the same wolf-crying the
        // positions merge already avoids.
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        assert!(begin(&mut phase, "10.00").is_some());
    }

    #[test]
    fn begin_is_a_synchronous_atomic_guard_against_a_second_confirm() {
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        assert!(begin(&mut phase, "10").is_some());
        assert!(
            begin(&mut phase, "10").is_none(),
            "a second confirm in the same frame must be refused"
        );
    }

    #[test]
    fn arming_and_disarming_are_both_refused_while_in_flight() {
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        begin(&mut phase, "10").expect("first confirm");
        assert_eq!(
            arm(&mut phase, "BTC-USD.X", RowAction::Close, "0.5"),
            ArmOutcome::RefusedInFlight
        );
        assert_eq!(disarm(&mut phase), DisarmOutcome::RefusedInFlight);
    }

    #[test]
    fn settle_matches_on_the_key_actually_sent() {
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        let sent = begin(&mut phase, "10").expect("confirm");
        assert_eq!(
            settle(&mut phase, &sent.client_order_id, ActionOutcome::Done),
            SettleOutcome::Settled
        );
    }

    #[test]
    fn a_late_response_from_a_superseded_action_is_ignored() {
        // The whole late-response defense: a response whose key is not the
        // one in flight must never clobber the current phase.
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        let sent = begin(&mut phase, "10").expect("confirm");
        assert_eq!(
            settle(&mut phase, &sent.client_order_id, ActionOutcome::Done),
            SettleOutcome::Settled
        );

        let before = phase.clone();
        assert_eq!(
            settle(
                &mut phase,
                "capy-00000000-0000-0000-0000-000000000000",
                ActionOutcome::Done
            ),
            SettleOutcome::Ignored
        );
        assert_eq!(phase, before, "an ignored settle must not mutate the phase");
    }

    #[test]
    fn a_wrong_key_settle_while_genuinely_in_flight_is_ignored_without_mutation() {
        // Important 1 (Task 2 review). The test above moves the phase to
        // `Settled` before its mismatched-key `settle`, so that second call
        // hits the FIRST guard (`phase` is not `InFlight` at all) and never
        // reaches the `client_order_id != sent_key` comparison. This test
        // exercises that comparison directly: the phase is still genuinely
        // `InFlight` when the wrong key arrives.
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        let sent = begin(&mut phase, "10").expect("confirm");

        let before = phase.clone();
        assert_eq!(
            settle(
                &mut phase,
                "capy-00000000-0000-0000-0000-000000000000",
                ActionOutcome::Done
            ),
            SettleOutcome::Ignored
        );
        assert_eq!(
            phase, before,
            "a wrong-key settle must not mutate a genuinely in-flight phase"
        );
        assert!(
            matches!(&phase, ActionPhase::InFlight(a) if a.client_order_id == sent.client_order_id)
        );
    }

    #[test]
    fn cancel_orders_does_not_mint_an_order_key() {
        // Cancel-open-orders places no order, so there is no idempotency key
        // to mint. Minting one would imply a dedup that does not exist.
        let mut phase = ActionPhase::Idle;
        let _ = arm(&mut phase, "AAPL.US", RowAction::CancelOrders, "10");
        match &phase {
            ActionPhase::Armed(a) => assert!(a.client_order_id.is_empty()),
            other => panic!("expected Armed, got {other:?}"),
        }
    }

    #[test]
    fn settling_leaves_the_outcome_addressable_to_its_row() {
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        let sent = begin(&mut phase, "10").expect("confirm");
        let _ = settle(&mut phase, &sent.client_order_id, ActionOutcome::Done);
        match &phase {
            ActionPhase::Settled {
                instrument_id,
                action,
                ..
            } => {
                assert_eq!(instrument_id, "AAPL.US");
                assert_eq!(*action, RowAction::Close);
            }
            other => panic!("expected Settled, got {other:?}"),
        }
    }

    #[test]
    fn a_cancel_orders_row_arms_confirms_and_settles_with_an_empty_key() {
        // Minor (Task 2 review). cancel_orders_does_not_mint_an_order_key
        // only checks the armed snapshot; this drives the whole
        // arm -> begin -> settle sequence for RowAction::CancelOrders end to
        // end, since it places no order and therefore settles on the empty
        // key -- a path previously asserted only by a doc comment.
        let mut phase = ActionPhase::Idle;
        assert_eq!(
            arm(&mut phase, "AAPL.US", RowAction::CancelOrders, "10"),
            ArmOutcome::Armed
        );
        let sent = begin(&mut phase, "10").expect("confirm");
        assert_eq!(sent.client_order_id, "");
        assert_eq!(
            settle(&mut phase, "", ActionOutcome::Done),
            SettleOutcome::Settled
        );
        match &phase {
            ActionPhase::Settled {
                instrument_id,
                action,
                ..
            } => {
                assert_eq!(instrument_id, "AAPL.US");
                assert_eq!(*action, RowAction::CancelOrders);
            }
            other => panic!("expected Settled, got {other:?}"),
        }
    }

    #[test]
    fn an_unparseable_ledger_quantity_falls_back_to_an_exact_string_compare() {
        // Minor (Task 2 review). same_quantity's fallback branch (neither
        // side, or one side, fails to parse as Decimal) had no coverage.
        // An unreadable armed quantity is "unknown", not "changed": an
        // identical unreadable string must still be accepted...
        let mut phase = ActionPhase::Idle;
        assert_eq!(
            arm(&mut phase, "AAPL.US", RowAction::Close, "not-a-number"),
            ArmOutcome::Armed
        );
        assert!(
            begin(&mut phase, "not-a-number").is_some(),
            "an identical unreadable quantity must not be treated as a change"
        );

        // ...but a DIFFERENT unreadable string must still refuse the confirm,
        // since a decimal compare cannot vouch for it either way.
        let mut phase = ActionPhase::Idle;
        assert_eq!(
            arm(&mut phase, "AAPL.US", RowAction::Close, "not-a-number"),
            ArmOutcome::Armed
        );
        assert!(
            begin(&mut phase, "also-not-a-number").is_none(),
            "two different unreadable quantities must not be treated as unchanged"
        );
        assert_eq!(phase, ActionPhase::Idle);
    }
}
