//! Pure classification of a broker `event` string into an order [`Status`], plus
//! the monotonic guard that keeps the state machine robust to at-least-once
//! redelivery and cross-partition interleaving.
//!
//! `event` is Alpaca's raw, never-enum-narrowed string (slice A preserves it),
//! so the mapping is the single place the open vocabulary meets our closed
//! `Status`. Events we don't map are *informational* — recorded by the shell but
//! not a lifecycle transition.

use contracts::proto::orders::Status;

/// Classify a broker `event` into the lifecycle [`Status`] it represents, or
/// `None` for an informational event (`done_for_day`, `pending_cancel`,
/// `stopped`, …, or any unknown/future event) that does not move order status.
pub fn status_for_event(event: &str) -> Option<Status> {
    match event {
        "pending_new" => Some(Status::New),
        "new" | "accepted" | "replaced" => Some(Status::Accepted),
        "partial_fill" => Some(Status::PartiallyFilled),
        "fill" => Some(Status::Filled),
        "canceled" => Some(Status::Canceled),
        "rejected" => Some(Status::Rejected),
        "expired" => Some(Status::Expired),
        _ => None,
    }
}

/// Monotonic lifecycle rank. Higher = later. All terminal states share the top
/// rank so none can transition into another (a `fill` after a `canceled`, or
/// vice versa, is impossible).
fn rank(status: Status) -> u8 {
    match status {
        Status::Unspecified => 0,
        Status::New => 1,
        Status::Accepted => 2,
        Status::PartiallyFilled => 3,
        Status::Filled | Status::Canceled | Status::Rejected | Status::Expired => 4,
    }
}

/// A terminal status is absorbing — no further transition is accepted.
pub fn is_terminal(status: Status) -> bool {
    rank(status) == 4
}

/// Should a transition from `current` to `next` be accepted? Accept only a
/// strictly higher rank, with one exception: `PartiallyFilled → PartiallyFilled`
/// is accepted so successive partial fills accumulate. This rejects out-of-order
/// and duplicate frames (a late `new` after a `fill`) without trusting the wire
/// order, and makes terminal states absorbing.
pub fn advances(current: Status, next: Status) -> bool {
    if is_terminal(current) {
        return false;
    }
    if current == Status::PartiallyFilled && next == Status::PartiallyFilled {
        return true;
    }
    rank(next) > rank(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_each_lifecycle_event_to_its_status() {
        assert_eq!(status_for_event("pending_new"), Some(Status::New));
        assert_eq!(status_for_event("new"), Some(Status::Accepted));
        assert_eq!(status_for_event("accepted"), Some(Status::Accepted));
        assert_eq!(status_for_event("replaced"), Some(Status::Accepted));
        assert_eq!(
            status_for_event("partial_fill"),
            Some(Status::PartiallyFilled)
        );
        assert_eq!(status_for_event("fill"), Some(Status::Filled));
        assert_eq!(status_for_event("canceled"), Some(Status::Canceled));
        assert_eq!(status_for_event("rejected"), Some(Status::Rejected));
        assert_eq!(status_for_event("expired"), Some(Status::Expired));
    }

    #[test]
    fn informational_and_unknown_events_map_to_none() {
        for event in [
            "done_for_day",
            "pending_cancel",
            "pending_replace",
            "stopped",
            "calculated",
            "suspended",
            "order_cancel_rejected",
            "order_replace_rejected",
            "some_future_event_we_dont_know",
            "",
        ] {
            assert_eq!(status_for_event(event), None, "event {event:?}");
        }
    }

    #[test]
    fn lifecycle_advances_forward() {
        assert!(advances(Status::Unspecified, Status::New));
        assert!(advances(Status::New, Status::Accepted));
        assert!(advances(Status::Accepted, Status::PartiallyFilled));
        assert!(advances(Status::PartiallyFilled, Status::Filled));
        assert!(advances(Status::Accepted, Status::Filled));
    }

    #[test]
    fn successive_partial_fills_are_accepted() {
        assert!(advances(Status::PartiallyFilled, Status::PartiallyFilled));
    }

    #[test]
    fn out_of_order_and_duplicate_transitions_are_rejected() {
        // A late/duplicate lower-or-equal rank must not regress the order.
        assert!(!advances(Status::Accepted, Status::New));
        assert!(!advances(Status::Accepted, Status::Accepted));
        assert!(!advances(Status::PartiallyFilled, Status::Accepted));
        assert!(!advances(Status::Filled, Status::PartiallyFilled));
    }

    #[test]
    fn terminal_states_are_absorbing() {
        for terminal in [
            Status::Filled,
            Status::Canceled,
            Status::Rejected,
            Status::Expired,
        ] {
            assert!(is_terminal(terminal));
            // Nothing transitions out of a terminal state — not even another
            // terminal (a broker `canceled` arriving after a `fill` is ignored).
            for next in [
                Status::New,
                Status::Accepted,
                Status::PartiallyFilled,
                Status::Filled,
                Status::Canceled,
            ] {
                assert!(!advances(terminal, next), "{terminal:?} -> {next:?}");
            }
        }
    }

    #[test]
    fn non_terminal_states_are_not_terminal() {
        for s in [
            Status::Unspecified,
            Status::New,
            Status::Accepted,
            Status::PartiallyFilled,
        ] {
            assert!(!is_terminal(s));
        }
    }
}
