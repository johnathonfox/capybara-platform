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
pub fn apply(
    current: Option<OrderState>,
    u: &BrokerOrderUpdate,
    record: &SubmissionRecord,
) -> Outcome {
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

    let emit = order_event(&next, record);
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

/// What this platform's own records say about an order.
///
/// Looked up by the shell in `order_submissions` — the row written before the
/// order is sent — and passed in, so this module stays pure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmissionRecord {
    /// No record of submitting this order, nor the entry it protects.
    None,
    /// We submitted it. `strategy_id` is set when a bot did, absent when the
    /// operator did.
    Ours { strategy_id: Option<String> },
}

/// The entry order a protective leg guards, if this id is one.
///
/// A protective order is `capy-<uuid>-prot-<n>` and has **no
/// `order_submissions` row of its own** — the entry's row carries
/// `protective_order_id`. So a lookup on the leg's own id finds nothing, and
/// without this the guard on a bot's position would be attributed to nobody and
/// classified as somebody else's order.
pub fn protected_entry_id(order_id: &str) -> Option<&str> {
    let (parent, attempt) = order_id.rsplit_once("-prot-")?;
    if parent.is_empty() || attempt.is_empty() || !attempt.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(parent)
}

/// Who placed this order, and for which strategy.
///
/// The submission record decides it, because that is the thing that actually
/// knows: a row with a `strategy_id` was placed by a bot running that strategy,
/// a row without one was placed by the operator, and no row at all means this
/// platform did not place it.
///
/// The id prefix is kept as a **fallback, not the rule**. Where the record is
/// missing but the id is unmistakably ours, MANUAL is the safe reading: it
/// declines to call our own order somebody else's on the strength of a lookup
/// that may simply have missed. The reverse default would be worse — a missing
/// row would quietly disown a real position.
///
/// Returns the strategy id alongside, because the two must not disagree: the
/// proto says `strategy_id` is "set when origin = BOT", and BOT is precisely
/// the case where the record carried one.
pub fn attribute(order_id: &str, record: &SubmissionRecord) -> (Origin, String) {
    match record {
        SubmissionRecord::Ours {
            strategy_id: Some(id),
        } if !id.is_empty() => (Origin::Bot, id.clone()),
        SubmissionRecord::Ours { .. } => (Origin::Manual, String::new()),
        SubmissionRecord::None if order_id.starts_with(OURS) => (Origin::Manual, String::new()),
        SubmissionRecord::None => (Origin::External, String::new()),
    }
}

/// Build the emitted `OrderEvent` from the projected state. `account_id` is
/// filled by a later slice; `strategy_id` stays empty, and for an EXTERNAL
/// order it must stay empty permanently — attributing someone else's trade to
/// one of our strategies would corrupt that strategy's P&L.
fn order_event(s: &OrderState, record: &SubmissionRecord) -> OrderEvent {
    let (origin, strategy_id) = attribute(&s.order_id, record);
    OrderEvent {
        order_id: s.order_id.clone(),
        broker_order_id: s.broker_order_id.clone(),
        account_id: String::new(),
        instrument_id: s.instrument_id.clone(),
        side: s.side,
        status: s.status,
        origin: origin as i32,
        strategy_id,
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

    fn by_operator() -> SubmissionRecord {
        SubmissionRecord::Ours { strategy_id: None }
    }

    fn by_bot(id: &str) -> SubmissionRecord {
        SubmissionRecord::Ours {
            strategy_id: Some(id.to_string()),
        }
    }

    /// The distinction that was missing entirely until now: both of these were
    /// recorded as MANUAL, so a bot's trade and the operator's were the same
    /// thing to the ledger.
    #[test]
    fn a_submission_with_a_strategy_is_a_bot_and_one_without_is_the_operator() {
        assert_eq!(
            attribute(MINE, &by_bot("btc-1h-zscore-mean-reversion-tight")),
            (
                Origin::Bot,
                "btc-1h-zscore-mean-reversion-tight".to_string()
            )
        );
        assert_eq!(
            attribute(MINE, &by_operator()),
            (Origin::Manual, String::new())
        );
    }

    /// `strategy_id` and `origin` must never disagree — the proto defines the
    /// field as "set when origin = BOT", so a MANUAL order carrying one, or a
    /// BOT order without one, would make the pair unreadable.
    #[test]
    fn only_a_bot_order_carries_a_strategy_id() {
        for record in [
            by_operator(),
            SubmissionRecord::None,
            // An empty string is not attribution; it must read as absent
            // rather than as a strategy named "".
            SubmissionRecord::Ours {
                strategy_id: Some(String::new()),
            },
        ] {
            let (origin, strategy) = attribute(MINE, &record);
            assert_ne!(origin, Origin::Bot);
            assert!(strategy.is_empty(), "{record:?} must carry no strategy");
        }
    }

    /// A protective leg has no submission row of its own, so the shell resolves
    /// it to the entry it guards. Here that resolution has already happened, and
    /// the leg inherits the position's attribution — a bot's stop is the bot's.
    #[test]
    fn a_protective_leg_inherits_the_entry_it_guards() {
        assert_eq!(protected_entry_id(&format!("{MINE}-prot-1")), Some(MINE));
        assert_eq!(protected_entry_id(&format!("{MINE}-prot-12")), Some(MINE));
        assert_eq!(protected_entry_id(MINE), None);
        // Not a protective suffix: no digits, so nothing to strip.
        assert_eq!(protected_entry_id("capy-x-prot-"), None);
        assert_eq!(protected_entry_id("capy-x-prot-abc"), None);

        assert_eq!(
            attribute(&format!("{MINE}-prot-1"), &by_bot("soxl-long-only")),
            (Origin::Bot, "soxl-long-only".to_string())
        );
    }

    /// Belt and braces, and the direction of the default matters. With no
    /// record at all, an id that is unmistakably ours reads as MANUAL rather
    /// than EXTERNAL: a lookup that missed must not disown a real position.
    #[test]
    fn a_missing_record_falls_back_to_the_id_and_never_disowns_us() {
        assert_eq!(
            attribute(MINE, &SubmissionRecord::None),
            (Origin::Manual, String::new())
        );
        assert_eq!(
            attribute(&format!("{MINE}-prot-3"), &SubmissionRecord::None),
            (Origin::Manual, String::new())
        );
    }

    /// The real thing, verbatim: the id of an order found on the paper account
    /// on 2026-08-17 that this platform never submitted.
    #[test]
    fn an_id_we_never_minted_is_external() {
        let none = SubmissionRecord::None;
        for id in [
            "ce399976-d94f-4d9b-b883-af540e93d0d3",
            "",
            // Near-misses, so the prefix is a prefix and not a substring search.
            "not-capy-123",
            "CAPY-123",
        ] {
            assert_eq!(
                attribute(id, &none),
                (Origin::External, String::new()),
                "{id:?} must read as external"
            );
        }
    }

    /// The end-to-end shape of the bug this closes: a foreign order flows all
    /// the way through the fold and comes out labelled EXTERNAL rather than as
    /// the operator's, and carries no strategy attribution.
    #[test]
    fn a_foreign_order_emits_as_external_with_no_strategy() {
        let mut u = update("new");
        u.client_order_id = "ce399976-d94f-4d9b-b883-af540e93d0d3".to_string();
        let emit = apply(None, &u, &SubmissionRecord::None)
            .emit
            .expect("new order emits");

        assert_eq!(emit.origin, Origin::External as i32);
        assert!(
            emit.strategy_id.is_empty(),
            "someone else's trade must never be attributed to one of our strategies"
        );
    }

    #[test]
    fn a_new_order_is_created_and_emits() {
        let out = apply(None, &update("new"), &SubmissionRecord::None);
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
        let out = apply(None, &u, &SubmissionRecord::None);
        assert_eq!(out.next.order_id, "brk-1");
    }

    #[test]
    fn fill_advances_from_accepted_and_carries_cumulative_fills() {
        let accepted = apply(None, &update("new"), &SubmissionRecord::None).next;
        let mut u = update("fill");
        u.filled_qty = "10".to_string();
        u.filled_avg_price = "140.50".to_string();
        u.ts_event_ns = 2_000;
        let out = apply(Some(accepted), &u, &SubmissionRecord::None);
        assert_eq!(out.next.status, Status::Filled as i32);
        assert_eq!(out.next.filled_qty, "10");
        assert_eq!(out.next.avg_fill_px, "140.50");
        let emit = out.emit.expect("fill emits");
        assert_eq!(emit.status, Status::Filled as i32);
        assert_eq!(emit.avg_fill_px, "140.50");
    }

    #[test]
    fn successive_partial_fills_accumulate_and_each_emits() {
        let mut state = apply(None, &update("new"), &SubmissionRecord::None).next;

        let mut p1 = update("partial_fill");
        p1.filled_qty = "3".to_string();
        p1.filled_avg_price = "140.00".to_string();
        let out1 = apply(Some(state), &p1, &SubmissionRecord::None);
        assert_eq!(out1.next.status, Status::PartiallyFilled as i32);
        assert_eq!(out1.next.filled_qty, "3");
        assert!(out1.emit.is_some());
        state = out1.next;

        let mut p2 = update("partial_fill");
        p2.filled_qty = "7".to_string();
        p2.filled_avg_price = "140.20".to_string();
        let out2 = apply(Some(state), &p2, &SubmissionRecord::None);
        assert_eq!(out2.next.status, Status::PartiallyFilled as i32);
        assert_eq!(out2.next.filled_qty, "7");
        assert!(out2.emit.is_some(), "each partial fill emits");
    }

    #[test]
    fn informational_event_does_not_change_status_or_emit() {
        let accepted = apply(None, &update("new"), &SubmissionRecord::None).next;
        let out = apply(
            Some(accepted.clone()),
            &update("pending_cancel"),
            &SubmissionRecord::None,
        );
        assert_eq!(out.next.status, accepted.status);
        assert!(out.emit.is_none());
    }

    #[test]
    fn out_of_order_frame_is_a_no_op() {
        let filled = apply(
            Some(apply(None, &update("new"), &SubmissionRecord::None).next),
            &update("fill"),
            &SubmissionRecord::None,
        )
        .next;
        // A late `new` after a `fill` must not regress or re-emit.
        let out = apply(
            Some(filled.clone()),
            &update("new"),
            &SubmissionRecord::None,
        );
        assert_eq!(out.next.status, Status::Filled as i32);
        assert!(out.emit.is_none());
    }

    #[test]
    fn duplicate_event_emits_only_once() {
        let accepted = apply(None, &update("new"), &SubmissionRecord::None).next;
        // Re-applying the same `new` (a redelivery) is a guard no-op.
        let out = apply(Some(accepted), &update("new"), &SubmissionRecord::None);
        assert!(out.emit.is_none());
    }

    #[test]
    fn rejected_records_the_event_as_reason() {
        let out = apply(None, &update("rejected"), &SubmissionRecord::None);
        assert_eq!(out.next.status, Status::Rejected as i32);
        assert_eq!(out.next.reason, "rejected");
        assert_eq!(out.emit.unwrap().reason, "rejected");
    }

    #[test]
    fn empty_side_degrades_to_unspecified_without_panicking() {
        let mut u = update("new");
        u.side = String::new();
        let out = apply(None, &u, &SubmissionRecord::None);
        assert_eq!(out.next.side, Side::Unspecified as i32);
    }
}
