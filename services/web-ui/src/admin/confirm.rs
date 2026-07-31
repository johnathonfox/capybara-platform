//! The typed-phrase confirmation and in-flight guard for the panic screen.
//!
//! **Why a typed phrase and not a modal:** Dioxus 0.7.9 ships no focus trap and
//! native `<dialog>` only gets modal semantics through a JS `showModal()` call,
//! so this app uses no overlay modals anywhere (see the SP3 spec's UI
//! architecture section). The confirmation is a phrase the operator types on a
//! dedicated route.
//!
//! **The phrase must match exactly** — no trimming, no case folding. It is the
//! last thing between a click and closing every position on the account.

use crate::admin::panic::PanicOutcome;

/// The phrase the operator must type. Deliberately not a word they would type
/// by reflex.
pub const REQUIRED_PHRASE: &str = "PANIC CLOSE EVERYTHING";

/// Exact match. See the module doc for why this is not lenient.
#[must_use]
pub fn phrase_matches(typed: &str) -> bool {
    typed == REQUIRED_PHRASE
}

/// The screen's single phase.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum PanicPhase {
    /// Nothing running; the operator may type the phrase.
    #[default]
    Idle,
    /// A sweep is running. The button is disabled and the screen says so — the
    /// sweep is genuinely slow (one open-orders list + N cancels + one position
    /// read + one place per instrument, all through one shared RateGate), so
    /// this state must be real, not optimistic.
    InFlight,
    /// A sweep finished. The outcome stays until another is started —
    /// **never auto-dismissed**, because an `unprotected` list vanishing on a
    /// timer is exactly the failure this screen exists to prevent.
    Settled(PanicOutcome),
}

/// Result of [`begin`].
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeginOutcome {
    Started,
    /// The typed phrase did not match exactly. Nothing happened.
    PhraseMismatch,
    /// A sweep is already running in this tab.
    RefusedInFlight,
}

/// Result of [`settle`].
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettleOutcome {
    Settled,
    /// No sweep was in flight — a late or duplicate response. Dropped without
    /// touching the phase.
    Ignored,
}

/// Start a sweep. **Must be the first statement of the click handler**, before
/// any `.await` or `spawn`: Dioxus polls an async handler once synchronously
/// and a signal write lands immediately, so a second same-frame click really
/// does observe `InFlight` and is refused.
///
/// Refuses unless the phrase matches exactly, including from a `Settled`
/// screen — a second sweep must cost the same deliberate act as the first.
pub fn begin(phase: &mut PanicPhase, typed: &str) -> BeginOutcome {
    if matches!(phase, PanicPhase::InFlight) {
        return BeginOutcome::RefusedInFlight;
    }
    if !phrase_matches(typed) {
        return BeginOutcome::PhraseMismatch;
    }
    *phase = PanicPhase::InFlight;
    BeginOutcome::Started
}

/// Record the sweep's outcome. Ignored unless a sweep is in flight.
///
/// There is no id to match on here — unlike the close path, only one panic can
/// be in flight per tab, and the server's own in-flight guard answers a
/// concurrent second sweep with a 409.
pub fn settle(phase: &mut PanicPhase, outcome: PanicOutcome) -> SettleOutcome {
    if !matches!(phase, PanicPhase::InFlight) {
        return SettleOutcome::Ignored;
    }
    *phase = PanicPhase::Settled(outcome);
    SettleOutcome::Settled
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::admin::panic::{PanicOutcome, PanicReport};

    #[test]
    fn the_exact_phrase_is_required() {
        assert!(phrase_matches(REQUIRED_PHRASE));
    }

    #[test]
    fn a_near_miss_does_not_match() {
        // The last thing between a click and closing every position on the
        // account. No fuzzy matching, no case folding, no trim-to-match.
        assert!(!phrase_matches(""));
        assert!(!phrase_matches("panic"));
        assert!(!phrase_matches(&REQUIRED_PHRASE.to_lowercase()));
        assert!(!phrase_matches(&format!("{REQUIRED_PHRASE} ")));
        assert!(!phrase_matches(&format!(" {REQUIRED_PHRASE}")));
    }

    #[test]
    fn begin_is_refused_until_the_phrase_matches() {
        let mut phase = PanicPhase::Idle;
        assert_eq!(
            begin(&mut phase, "not the phrase"),
            BeginOutcome::PhraseMismatch
        );
        assert_eq!(phase, PanicPhase::Idle);
    }

    #[test]
    fn begin_is_a_synchronous_atomic_guard_against_a_second_click() {
        let mut phase = PanicPhase::Idle;
        assert_eq!(begin(&mut phase, REQUIRED_PHRASE), BeginOutcome::Started);
        assert_eq!(phase, PanicPhase::InFlight);
        assert_eq!(
            begin(&mut phase, REQUIRED_PHRASE),
            BeginOutcome::RefusedInFlight
        );
    }

    #[test]
    fn a_settled_screen_can_be_run_again_only_after_retyping_the_phrase() {
        // A second sweep is a real, destructive action. It must cost the same
        // deliberate act as the first.
        let mut phase = PanicPhase::InFlight;
        assert_eq!(
            settle(&mut phase, PanicOutcome::Unreachable),
            SettleOutcome::Settled
        );
        assert_eq!(
            begin(&mut phase, "stale text"),
            BeginOutcome::PhraseMismatch
        );
        assert_eq!(begin(&mut phase, REQUIRED_PHRASE), BeginOutcome::Started);
    }

    #[test]
    fn settling_when_nothing_is_in_flight_is_ignored_and_changes_nothing() {
        let mut phase = PanicPhase::Idle;
        assert_eq!(
            settle(&mut phase, PanicOutcome::Unreachable),
            SettleOutcome::Ignored
        );
        assert_eq!(phase, PanicPhase::Idle);
    }

    #[test]
    fn the_outcome_survives_on_screen_until_another_sweep_starts() {
        // No auto-dismiss: an unprotected list must not vanish on a timer.
        let mut phase = PanicPhase::InFlight;
        let report = PanicReport {
            unprotected: vec!["BTC-USD.X".into()],
            ..Default::default()
        };
        let _ = settle(&mut phase, PanicOutcome::Swept(report));
        match &phase {
            PanicPhase::Settled(PanicOutcome::Swept(r)) => {
                assert_eq!(r.unprotected, vec!["BTC-USD.X".to_string()]);
            }
            other => panic!("expected Settled, got {other:?}"),
        }
    }
}
