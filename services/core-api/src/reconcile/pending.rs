//! Resolve stale `pending` submission rows (D's write-ahead) against broker
//! truth: present at the broker ⇒ the submit landed; absent past a grace window
//! ⇒ it never landed — **provided the fetch was complete**. Pure — the sweep
//! supplies broker facts + the clock.

use std::collections::HashSet;

/// What to do with one `pending` `order_submissions` row this sweep.
#[derive(Debug, PartialEq, Eq)]
pub enum PendingResolution {
    /// The order exists at the broker → mark `submitted`.
    Submitted,
    /// Absent from a COMPLETE fetch and older than the grace window → the
    /// submit never landed; `failed`.
    Failed,
    /// Absent but still young → leave it; the broker may still be acking.
    Leave,
    /// Absent and older than the grace window, but the fetch filled its page,
    /// so the order may simply be past the cut: absence is unproven. The sweep
    /// asks the broker for this key alone before deciding.
    ///
    /// Marking it `failed` here was the defect: `failed` means "the broker
    /// positively holds no order under this key", which unlocks a same-key
    /// resend (#82) and tells the operator nothing was placed — for an order
    /// that may be resting. A truncated page can prove presence, never absence.
    Unconfirmed,
}

/// Decide a pending row's fate. `broker_client_ids` are the `client_order_id`s
/// present in this sweep's broker fetch; `broker_page_complete` says whether
/// that fetch held EVERY order in the window (false when it filled its page
/// limit); `grace_ns`/`now_ns`/`ts_submitted` are nanoseconds.
pub fn resolve_pending(
    client_order_id: &str,
    ts_submitted: i64,
    broker_client_ids: &HashSet<String>,
    broker_page_complete: bool,
    grace_ns: i64,
    now_ns: i64,
) -> PendingResolution {
    if broker_client_ids.contains(client_order_id) {
        PendingResolution::Submitted
    } else if now_ns - ts_submitted < grace_ns {
        PendingResolution::Leave
    } else if broker_page_complete {
        PendingResolution::Failed
    } else {
        PendingResolution::Unconfirmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn ids(items: &[&str]) -> HashSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn present_at_broker_is_submitted() {
        let at = ids(&["capy-1"]);
        assert_eq!(
            resolve_pending("capy-1", 0, &at, true, 30, 1_000),
            PendingResolution::Submitted
        );
    }

    /// Presence is proven by any page, complete or not: the order is there.
    #[test]
    fn present_on_a_truncated_page_is_still_submitted() {
        let at = ids(&["capy-1"]);
        assert_eq!(
            resolve_pending("capy-1", 0, &at, false, 30, 1_000),
            PendingResolution::Submitted
        );
    }

    #[test]
    fn absent_and_older_than_grace_is_failed() {
        let at = ids(&[]);
        // now - ts_submitted = 100 >= grace 30
        assert_eq!(
            resolve_pending("capy-1", 0, &at, true, 30, 100),
            PendingResolution::Failed
        );
    }

    #[test]
    fn absent_but_younger_than_grace_is_left() {
        let at = ids(&[]);
        // now - ts_submitted = 10 < grace 30
        assert_eq!(
            resolve_pending("capy-1", 0, &at, true, 30, 10),
            PendingResolution::Leave
        );
    }

    #[test]
    fn exactly_at_grace_boundary_is_failed() {
        let at = ids(&[]);
        assert_eq!(
            resolve_pending("capy-1", 0, &at, true, 30, 30),
            PendingResolution::Failed
        );
    }

    /// The defect: a full page cannot prove an order absent. Past grace, the
    /// row is neither failed nor left — it is handed back for a per-key check.
    #[test]
    fn absent_past_grace_on_a_truncated_page_is_unconfirmed_not_failed() {
        let at = ids(&[]);
        assert_eq!(
            resolve_pending("capy-1", 0, &at, false, 30, 100),
            PendingResolution::Unconfirmed
        );
    }

    /// Young rows are left alone whatever the page looked like: the grace
    /// window exists so the broker can finish acking, and a per-key read
    /// before it elapses would only race the same ack.
    #[test]
    fn absent_and_young_on_a_truncated_page_is_left() {
        let at = ids(&[]);
        assert_eq!(
            resolve_pending("capy-1", 0, &at, false, 30, 10),
            PendingResolution::Leave
        );
    }
}
