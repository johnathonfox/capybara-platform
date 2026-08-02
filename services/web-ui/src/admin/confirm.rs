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
//!
//! **Late responses are matched on attempt identity, not on phase shape alone**
//! (coordinator review, Task 2 fix-up). The sweep this screen drives is
//! genuinely slow, so this sequence is reachable: sweep #1 begins, its
//! response is delayed, #1 is settled anyway once the answer eventually
//! arrives, the operator retypes the phrase and starts sweep #2, and then #1's
//! response — which was merely slow, not lost — turns out to have been
//! duplicated or resent and arrives a second time while #2 is in flight.
//! Checking only `matches!(phase, InFlight)` cannot tell that late duplicate
//! from #2's real answer; it would silently settle #2's slot with #1's stale
//! report and the operator would read attempt #1's outcome believing it was
//! #2's. [`begin`] mints a monotonically increasing [`AttemptId`] (a plain
//! per-tab counter — no randomness needed, since only one tab ever owns this
//! phase) and returns it; [`settle`] takes that id back and ignores any
//! response whose id is not the one currently in flight, without mutating the
//! phase. Mirrors `crate::trading::action::settle`'s key-matched late-response
//! defense.

use crate::admin::panic::PanicOutcome;

/// The phrase the operator must type. Deliberately not a word they would type
/// by reflex.
pub const REQUIRED_PHRASE: &str = "PANIC CLOSE EVERYTHING";

/// Exact match. See the module doc for why this is not lenient.
#[must_use]
pub fn phrase_matches(typed: &str) -> bool {
    typed == REQUIRED_PHRASE
}

/// Identifies one sweep attempt. Minted by [`begin`] and carried forward by
/// both [`PanicPhase::InFlight`] and [`PanicPhase::Settled`] so [`settle`] can
/// tell a late response for a superseded attempt apart from the one currently
/// running — see the module doc. A plain per-tab counter, not a random id:
/// only one tab ever owns this phase, so there is nothing for two counters to
/// collide with.
pub type AttemptId = u64;

/// The screen's single phase.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum PanicPhase {
    /// Nothing running; the operator may type the phrase.
    #[default]
    Idle,
    /// A sweep is running under this attempt id. The button is disabled and
    /// the screen says so — the sweep is genuinely slow (one open-orders list,
    /// N cancels, one position read, one place per instrument, all through
    /// one shared RateGate), so this state must be real, not optimistic.
    InFlight(AttemptId),
    /// A sweep finished. The outcome stays until another is started —
    /// **never auto-dismissed**, because an `unprotected` list vanishing on a
    /// timer is exactly the failure this screen exists to prevent.
    Settled {
        id: AttemptId,
        outcome: PanicOutcome,
    },
}

/// Result of [`begin`].
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeginOutcome {
    /// Carries the [`AttemptId`] that [`settle`] must be called with. Pass
    /// this value through to the eventual response handler; never re-read it
    /// from the phase, which may have moved on by the time the response
    /// arrives.
    Started(AttemptId),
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
    /// The response's attempt id did not match the one in flight — a late
    /// response for a superseded attempt (see the module doc), or nothing was
    /// in flight at all. Dropped without touching the phase.
    Ignored,
}

/// Start a sweep. **Must be the first statement of the click handler**, before
/// any `.await` or `spawn`: Dioxus polls an async handler once synchronously
/// and a signal write lands immediately, so a second same-frame click really
/// does observe `InFlight` and is refused.
///
/// **Checks `InFlight` before the phrase, and deliberately in that order**: an
/// in-flight sweep must refuse a second click with
/// [`BeginOutcome::RefusedInFlight`] regardless of what was typed — even a
/// wrong phrase — never [`BeginOutcome::PhraseMismatch`]. The refusal reason
/// must describe the state the phase is actually in, not the string that
/// happened to be in the input.
///
/// Refuses unless the phrase matches exactly, including from a `Settled`
/// screen — a second sweep must cost the same deliberate act as the first.
///
/// Mints a fresh, monotonically increasing [`AttemptId`] on every successful
/// start and returns it inside [`BeginOutcome::Started`] — the caller must
/// hand that same id to [`settle`], never re-derive it.
pub fn begin(phase: &mut PanicPhase, typed: &str) -> BeginOutcome {
    if matches!(phase, PanicPhase::InFlight(_)) {
        return BeginOutcome::RefusedInFlight;
    }
    if !phrase_matches(typed) {
        return BeginOutcome::PhraseMismatch;
    }
    let id = next_attempt_id(phase);
    *phase = PanicPhase::InFlight(id);
    BeginOutcome::Started(id)
}

/// The id for a newly started attempt: one past whatever
/// [`PanicPhase::Settled`] last recorded, or the first id if nothing has ever
/// settled. [`begin`] has already refused an [`PanicPhase::InFlight`] phase by
/// the time this runs, so that arm is unreachable here — matched explicitly
/// rather than folded into a wildcard so this stays an exhaustive statement
/// about where ids come from.
fn next_attempt_id(phase: &PanicPhase) -> AttemptId {
    match phase {
        PanicPhase::Settled { id, .. } => id + 1,
        PanicPhase::Idle | PanicPhase::InFlight(_) => 1,
    }
}

/// Record the sweep's outcome, **matched on the attempt id actually in
/// flight**. A response whose id is not that one — a late response for a
/// superseded attempt (see the module doc) — is dropped without touching the
/// phase.
pub fn settle(phase: &mut PanicPhase, id: AttemptId, outcome: PanicOutcome) -> SettleOutcome {
    let PanicPhase::InFlight(in_flight_id) = phase else {
        return SettleOutcome::Ignored;
    };
    if *in_flight_id != id {
        return SettleOutcome::Ignored;
    }
    *phase = PanicPhase::Settled { id, outcome };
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
        // B5-BL8. The one near-miss the live run had to explain from browser
        // behaviour rather than from a test: `<input type=text>` strips CR/LF
        // before any handler sees the value, so a trailing newline cannot
        // reach `phrase_matches` through the UI. Pinned at the function level
        // anyway — `phrase_matches` is plain byte equality and must stay that
        // way regardless of what the DOM does or does not filter, so nobody
        // has to re-derive the argument from the browser next time.
        assert!(!phrase_matches(&format!("{REQUIRED_PHRASE}\n")));
        assert!(!phrase_matches(&format!("\n{REQUIRED_PHRASE}")));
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
        let id = match begin(&mut phase, REQUIRED_PHRASE) {
            BeginOutcome::Started(id) => id,
            other => panic!("expected Started, got {other:?}"),
        };
        assert_eq!(phase, PanicPhase::InFlight(id));
        assert_eq!(
            begin(&mut phase, REQUIRED_PHRASE),
            BeginOutcome::RefusedInFlight
        );
    }

    #[test]
    fn begin_refuses_in_flight_regardless_of_the_typed_text() {
        // Coordinator review, Important 1. `begin` checks `InFlight` before
        // the phrase (see its doc), but the test above always retypes the
        // CORRECT phrase for its second click, so swapping the two `if`
        // blocks would leave it green while silently reporting the wrong
        // refusal reason. This asserts the check order directly: a second
        // click with a WRONG phrase while in flight must still read
        // `RefusedInFlight`, never `PhraseMismatch`.
        let mut phase = PanicPhase::Idle;
        assert!(matches!(
            begin(&mut phase, REQUIRED_PHRASE),
            BeginOutcome::Started(_)
        ));
        assert_eq!(
            begin(&mut phase, "not the phrase"),
            BeginOutcome::RefusedInFlight
        );
    }

    #[test]
    fn a_settled_screen_can_be_run_again_only_after_retyping_the_phrase() {
        // A second sweep is a real, destructive action. It must cost the same
        // deliberate act as the first.
        let mut phase = PanicPhase::InFlight(1);
        assert_eq!(
            settle(&mut phase, 1, PanicOutcome::Unreachable),
            SettleOutcome::Settled
        );
        assert_eq!(
            begin(&mut phase, "stale text"),
            BeginOutcome::PhraseMismatch
        );
        assert!(matches!(
            begin(&mut phase, REQUIRED_PHRASE),
            BeginOutcome::Started(_)
        ));
    }

    #[test]
    fn settling_when_nothing_is_in_flight_is_ignored_and_changes_nothing() {
        let mut phase = PanicPhase::Idle;
        assert_eq!(
            settle(&mut phase, 1, PanicOutcome::Unreachable),
            SettleOutcome::Ignored
        );
        assert_eq!(phase, PanicPhase::Idle);
    }

    #[test]
    fn the_outcome_survives_on_screen_until_another_sweep_starts() {
        // No auto-dismiss: an unprotected list must not vanish on a timer.
        let mut phase = PanicPhase::InFlight(1);
        let report = PanicReport {
            unprotected: vec!["BTC-USD.X".into()],
            ..Default::default()
        };
        let _ = settle(&mut phase, 1, PanicOutcome::Swept(report));
        match &phase {
            PanicPhase::Settled {
                outcome: PanicOutcome::Swept(r),
                ..
            } => {
                assert_eq!(r.unprotected, vec!["BTC-USD.X".to_string()]);
            }
            other => panic!("expected Settled, got {other:?}"),
        }
    }

    #[test]
    fn a_late_response_for_a_superseded_attempt_is_ignored() {
        // Coordinator review, Important 2. Sweep #1 begins and settles
        // normally; the operator retypes and starts sweep #2; then #1's
        // response arrives a second time (a resend/duplicate, not merely
        // slow) while #2 is genuinely in flight. Matching only
        // `matches!(phase, InFlight)` could not tell #1's stale response from
        // #2's real one and would silently settle #2's slot with #1's
        // report -- the operator would read attempt #1's outcome believing it
        // belonged to #2.
        let mut phase = PanicPhase::Idle;
        let id1 = match begin(&mut phase, REQUIRED_PHRASE) {
            BeginOutcome::Started(id) => id,
            other => panic!("expected Started, got {other:?}"),
        };
        assert_eq!(
            settle(&mut phase, id1, PanicOutcome::Unreachable),
            SettleOutcome::Settled
        );

        let id2 = match begin(&mut phase, REQUIRED_PHRASE) {
            BeginOutcome::Started(id) => id,
            other => panic!("expected Started, got {other:?}"),
        };
        assert_ne!(id1, id2, "each attempt must get its own id");

        let before = phase.clone();
        // #1's response arrives again, late, while #2 is running.
        assert_eq!(
            settle(&mut phase, id1, PanicOutcome::Unreachable),
            SettleOutcome::Ignored
        );
        assert_eq!(
            phase, before,
            "a stale response for a superseded attempt must not mutate the phase"
        );

        // #2's own response still settles correctly.
        assert_eq!(
            settle(&mut phase, id2, PanicOutcome::Unreachable),
            SettleOutcome::Settled
        );
    }
}
