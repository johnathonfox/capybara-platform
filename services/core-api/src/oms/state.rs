//! The pure OMS fold: project one [`BrokerOrderUpdate`] onto the authoritative
//! order state, deciding whether it advances the lifecycle and, if so, what
//! `orders.OrderEvent` to emit. No I/O — the shell (`db`/`consume`) owns
//! persistence, dedup, and production.

use contracts::proto::broker::BrokerOrderUpdate;
use contracts::proto::orders::{OrderEvent, Origin, Side, Status};

use crate::oms::status::{advances, status_for_event};

/// The authoritative projected state of one order, rebuilt from broker truth.
/// Money/qty are decimal strings (never float), matching the wire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderState {
    pub order_id: String,
    pub broker_order_id: String,
    pub instrument_id: String,
    pub side: i32,
    pub status: i32,
    pub qty: String,
    pub filled_qty: String,
    pub avg_fill_px: String,
    pub limit_px: String,
    pub reason: String,
    pub ts_ns: i64,
}

/// Result of folding one update: the (possibly unchanged) next state, and the
/// `OrderEvent` to emit — `None` when the update was informational or the
/// monotonic guard rejected it (no lifecycle change, nothing to publish).
pub struct Outcome {
    pub next: OrderState,
    pub emit: Option<OrderEvent>,
}

/// Our order id for this update: the broker echoes our `client_order_id`; fall
/// back to the broker's own id if (unusually) we didn't set one.
fn order_id_of(u: &BrokerOrderUpdate) -> String {
    if !u.client_order_id.is_empty() {
        u.client_order_id.clone()
    } else {
        u.broker_order_id.clone()
    }
}

/// Map slice A's normalized lower-case side string to the `Side` enum code.
fn side_code(side: &str) -> i32 {
    match side {
        "buy" => Side::Buy as i32,
        "sell" => Side::Sell as i32,
        _ => Side::Unspecified as i32,
    }
}

/// A fresh projection for an order we haven't seen, carrying only its identity.
fn skeleton(u: &BrokerOrderUpdate) -> OrderState {
    OrderState {
        order_id: order_id_of(u),
        broker_order_id: u.broker_order_id.clone(),
        instrument_id: u.instrument_id.clone(),
        side: side_code(&u.side),
        status: Status::Unspecified as i32,
        qty: u.qty.clone(),
        filled_qty: String::new(),
        avg_fill_px: String::new(),
        limit_px: u.limit_px.clone(),
        reason: String::new(),
        ts_ns: 0,
    }
}

/// Fold one broker update into the order projection.
///
/// Only a mapped status that *advances* the lifecycle (per the monotonic guard)
/// mutates status/fills and emits an `OrderEvent`. Informational events and
/// out-of-order/duplicate frames are no-ops: the order is preserved (or created
/// as a skeleton so it exists), with `emit = None`. Pure and total — empty or
/// malformed fields degrade rather than panic.
pub fn apply(current: Option<OrderState>, u: &BrokerOrderUpdate) -> Outcome {
    let current_status = current
        .as_ref()
        .and_then(|s| Status::try_from(s.status).ok())
        .unwrap_or(Status::Unspecified);

    let advancing = matches!(status_for_event(&u.event), Some(s) if advances(current_status, s));
    if !advancing {
        let next = current.unwrap_or_else(|| skeleton(u));
        return Outcome { next, emit: None };
    }
    let new_status = status_for_event(&u.event).expect("advancing implies a mapped status");

    let mut next = current.unwrap_or_else(|| skeleton(u));
    // Refresh identity/terms from broker truth (only when the update carries a
    // value, so a partial frame never blanks a field we already have).
    if !u.broker_order_id.is_empty() {
        next.broker_order_id = u.broker_order_id.clone();
    }
    if !u.instrument_id.is_empty() {
        next.instrument_id = u.instrument_id.clone();
    }
    if !u.side.is_empty() {
        next.side = side_code(&u.side);
    }
    if !u.qty.is_empty() {
        next.qty = u.qty.clone();
    }
    if !u.limit_px.is_empty() {
        next.limit_px = u.limit_px.clone();
    }
    // Cumulative fills come straight from broker truth (slice A normalized them).
    if !u.filled_qty.is_empty() {
        next.filled_qty = u.filled_qty.clone();
    }
    if !u.filled_avg_price.is_empty() {
        next.avg_fill_px = u.filled_avg_price.clone();
    }
    next.status = new_status as i32;
    next.ts_ns = u.ts_event_ns;
    if matches!(
        new_status,
        Status::Canceled | Status::Rejected | Status::Expired
    ) {
        next.reason = u.event.clone();
    }

    let emit = order_event(&next);
    Outcome {
        next,
        emit: Some(emit),
    }
}

/// The prefix every client order id this platform mints carries.
///
/// Enforced in four independent places, which is what makes its ABSENCE
/// evidence rather than a guess: `submit::order::new_client_order_id` mints it,
/// `submit::client_id::validate` rejects a caller-supplied id without it,
/// `submit::protect::plan::protective_client_order_id` extends an id that has
/// it (`capy-<uuid>-prot-<n>`), and web-ui's `order::id` mirrors the same shape.
const OURS: &str = "capy-";

/// Who placed this order, decided from the id the broker echoed back.
///
/// An id without the [`OURS`] prefix cannot have come through this platform's
/// order path — every mint site enforces it and the submit endpoint rejects
/// anything else — so it was placed on the account by something else: another
/// environment sharing the key, the vendor dashboard, a separate tool. That is
/// still broker truth and still belongs in the ledger, but it is not ours.
///
/// Three such orders were found on the paper account on 2026-08-17, two of them
/// a same-second close-all across two asset classes.
///
/// **MANUAL vs BOT is still not decided here**, and this does not pretend
/// otherwise: everything of ours reports MANUAL, exactly as the hardcoded value
/// it replaces did. That placeholder predates this change (the comment here
/// used to read "`origin = MANUAL` for all Phase-2 orders") and separating the
/// two needs the submission record, not the id. What changed is only that "not
/// ours at all" is no longer indistinguishable from "ours".
pub fn origin_of(order_id: &str) -> Origin {
    if order_id.starts_with(OURS) {
        Origin::Manual
    } else {
        Origin::External
    }
}

/// Build the emitted `OrderEvent` from the projected state. `account_id` is
/// filled by a later slice; `strategy_id` stays empty, and for an EXTERNAL
/// order it must stay empty permanently — attributing someone else's trade to
/// one of our strategies would corrupt that strategy's P&L.
fn order_event(s: &OrderState) -> OrderEvent {
    OrderEvent {
        order_id: s.order_id.clone(),
        broker_order_id: s.broker_order_id.clone(),
        account_id: String::new(),
        instrument_id: s.instrument_id.clone(),
        side: s.side,
        status: s.status,
        origin: origin_of(&s.order_id) as i32,
        strategy_id: String::new(),
        qty: s.qty.clone(),
        filled_qty: s.filled_qty.clone(),
        limit_px: s.limit_px.clone(),
        avg_fill_px: s.avg_fill_px.clone(),
        reason: s.reason.clone(),
        ts_ns: s.ts_ns,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update(event: &str) -> BrokerOrderUpdate {
        BrokerOrderUpdate {
            event: event.to_string(),
            client_order_id: "ord-1".to_string(),
            broker_order_id: "brk-1".to_string(),
            instrument_id: "AAPL.US".to_string(),
            side: "buy".to_string(),
            qty: "10".to_string(),
            ts_event_ns: 1_000,
            ..Default::default()
        }
    }

    /// A realistic id of ours. The fixtures above use `ord-1`, which is fine
    /// for lifecycle assertions and is deliberately NOT used for the origin
    /// ones — `ord-1` classifies as EXTERNAL, correctly, and asserting MANUAL
    /// against it would only be possible by weakening the rule.
    const MINE: &str = "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427";

    #[test]
    fn an_id_we_minted_is_ours() {
        assert_eq!(origin_of(MINE), Origin::Manual);
    }

    /// The case a naive "looks like a bare UUID" test gets wrong. A protective
    /// leg is `capy-<uuid>-prot-<n>`; misreading it as foreign would orphan the
    /// order guarding a live position — and would then be reported as somebody
    /// else's trade.
    #[test]
    fn a_protective_leg_is_still_ours() {
        assert_eq!(origin_of(&format!("{MINE}-prot-1")), Origin::Manual);
        assert_eq!(origin_of(&format!("{MINE}-prot-7")), Origin::Manual);
    }

    /// The real thing, verbatim: the id of an order found on the paper account
    /// on 2026-08-17 that this platform never submitted.
    #[test]
    fn an_id_we_never_minted_is_external() {
        assert_eq!(
            origin_of("ce399976-d94f-4d9b-b883-af540e93d0d3"),
            Origin::External
        );
        assert_eq!(origin_of(""), Origin::External);
        // Near-misses, so the prefix is a prefix and not a substring search.
        assert_eq!(origin_of("not-capy-123"), Origin::External);
        assert_eq!(origin_of("CAPY-123"), Origin::External);
    }

    /// The end-to-end shape of the bug this closes: a foreign order flows all
    /// the way through the fold and comes out labelled EXTERNAL rather than as
    /// the operator's, and carries no strategy attribution.
    #[test]
    fn a_foreign_order_emits_as_external_with_no_strategy() {
        let mut u = update("new");
        u.client_order_id = "ce399976-d94f-4d9b-b883-af540e93d0d3".to_string();
        let emit = apply(None, &u).emit.expect("new order emits");

        assert_eq!(emit.origin, Origin::External as i32);
        assert!(
            emit.strategy_id.is_empty(),
            "someone else's trade must never be attributed to one of our strategies"
        );
    }

    #[test]
    fn a_new_order_is_created_and_emits() {
        let out = apply(None, &update("new"));
        assert_eq!(out.next.order_id, "ord-1");
        assert_eq!(out.next.broker_order_id, "brk-1");
        assert_eq!(out.next.instrument_id, "AAPL.US");
        assert_eq!(out.next.side, Side::Buy as i32);
        assert_eq!(out.next.status, Status::Accepted as i32);
        assert_eq!(out.next.qty, "10");
        let emit = out.emit.expect("new order emits");
        assert_eq!(emit.order_id, "ord-1");
        assert_eq!(emit.status, Status::Accepted as i32);
        // `ord-1` is not an id this platform could have minted, so EXTERNAL is
        // the right answer for this fixture. It asserted MANUAL until
        // 2026-08-17, when MANUAL was what every order got regardless.
        assert_eq!(emit.origin, Origin::External as i32);
        assert_eq!(emit.ts_ns, 1_000);
    }

    #[test]
    fn order_id_falls_back_to_broker_id_when_client_id_absent() {
        let mut u = update("new");
        u.client_order_id = String::new();
        let out = apply(None, &u);
        assert_eq!(out.next.order_id, "brk-1");
    }

    #[test]
    fn fill_advances_from_accepted_and_carries_cumulative_fills() {
        let accepted = apply(None, &update("new")).next;
        let mut u = update("fill");
        u.filled_qty = "10".to_string();
        u.filled_avg_price = "140.50".to_string();
        u.ts_event_ns = 2_000;
        let out = apply(Some(accepted), &u);
        assert_eq!(out.next.status, Status::Filled as i32);
        assert_eq!(out.next.filled_qty, "10");
        assert_eq!(out.next.avg_fill_px, "140.50");
        let emit = out.emit.expect("fill emits");
        assert_eq!(emit.status, Status::Filled as i32);
        assert_eq!(emit.avg_fill_px, "140.50");
    }

    #[test]
    fn successive_partial_fills_accumulate_and_each_emits() {
        let mut state = apply(None, &update("new")).next;

        let mut p1 = update("partial_fill");
        p1.filled_qty = "3".to_string();
        p1.filled_avg_price = "140.00".to_string();
        let out1 = apply(Some(state), &p1);
        assert_eq!(out1.next.status, Status::PartiallyFilled as i32);
        assert_eq!(out1.next.filled_qty, "3");
        assert!(out1.emit.is_some());
        state = out1.next;

        let mut p2 = update("partial_fill");
        p2.filled_qty = "7".to_string();
        p2.filled_avg_price = "140.20".to_string();
        let out2 = apply(Some(state), &p2);
        assert_eq!(out2.next.status, Status::PartiallyFilled as i32);
        assert_eq!(out2.next.filled_qty, "7");
        assert!(out2.emit.is_some(), "each partial fill emits");
    }

    #[test]
    fn informational_event_does_not_change_status_or_emit() {
        let accepted = apply(None, &update("new")).next;
        let out = apply(Some(accepted.clone()), &update("pending_cancel"));
        assert_eq!(out.next.status, accepted.status);
        assert!(out.emit.is_none());
    }

    #[test]
    fn out_of_order_frame_is_a_no_op() {
        let filled = apply(Some(apply(None, &update("new")).next), &update("fill")).next;
        // A late `new` after a `fill` must not regress or re-emit.
        let out = apply(Some(filled.clone()), &update("new"));
        assert_eq!(out.next.status, Status::Filled as i32);
        assert!(out.emit.is_none());
    }

    #[test]
    fn duplicate_event_emits_only_once() {
        let accepted = apply(None, &update("new")).next;
        // Re-applying the same `new` (a redelivery) is a guard no-op.
        let out = apply(Some(accepted), &update("new"));
        assert!(out.emit.is_none());
    }

    #[test]
    fn rejected_records_the_event_as_reason() {
        let out = apply(None, &update("rejected"));
        assert_eq!(out.next.status, Status::Rejected as i32);
        assert_eq!(out.next.reason, "rejected");
        assert_eq!(out.emit.unwrap().reason, "rejected");
    }

    #[test]
    fn empty_side_degrades_to_unspecified_without_panicking() {
        let mut u = update("new");
        u.side = String::new();
        let out = apply(None, &u);
        assert_eq!(out.next.side, Side::Unspecified as i32);
    }
}
