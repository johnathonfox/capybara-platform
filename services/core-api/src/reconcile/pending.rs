//! Resolve stale `pending` submission rows (D's write-ahead) against broker
//! truth: present at the broker ⇒ the submit landed; absent past a grace window
//! ⇒ it never landed. Pure — the sweep supplies broker facts + the clock.

use std::collections::HashSet;

/// What to do with one `pending` `order_submissions` row this sweep.
#[derive(Debug, PartialEq, Eq)]
pub enum PendingResolution {
    /// The order exists at the broker → mark `submitted`.
    Submitted,
    /// Absent and older than the grace window → the submit never landed; `failed`.
    Failed,
    /// Absent but still young → leave it; the broker may still be acking.
    Leave,
}

/// Decide a pending row's fate. `broker_client_ids` are the `client_order_id`s
/// present in this sweep's broker fetch; `grace_ns`/`now_ns`/`ts_submitted` are
/// nanoseconds.
pub fn resolve_pending(
    client_order_id: &str,
    ts_submitted: i64,
    broker_client_ids: &HashSet<String>,
    grace_ns: i64,
    now_ns: i64,
) -> PendingResolution {
    if broker_client_ids.contains(client_order_id) {
        PendingResolution::Submitted
    } else if now_ns - ts_submitted >= grace_ns {
        PendingResolution::Failed
    } else {
        PendingResolution::Leave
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
            resolve_pending("capy-1", 0, &at, 30, 1_000),
            PendingResolution::Submitted
        );
    }

    #[test]
    fn absent_and_older_than_grace_is_failed() {
        let at = ids(&[]);
        // now - ts_submitted = 100 >= grace 30
        assert_eq!(
            resolve_pending("capy-1", 0, &at, 30, 100),
            PendingResolution::Failed
        );
    }

    #[test]
    fn absent_but_younger_than_grace_is_left() {
        let at = ids(&[]);
        // now - ts_submitted = 10 < grace 30
        assert_eq!(
            resolve_pending("capy-1", 0, &at, 30, 10),
            PendingResolution::Leave
        );
    }

    #[test]
    fn exactly_at_grace_boundary_is_failed() {
        let at = ids(&[]);
        assert_eq!(
            resolve_pending("capy-1", 0, &at, 30, 30),
            PendingResolution::Failed
        );
    }
}
