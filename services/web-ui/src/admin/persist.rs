//! **Keeping the last sweep's report across a reload** (B5-BL1).
//!
//! # The hazard this closes
//!
//! `PanicPhase` is a plain `use_signal` owned by the `/admin/panic` route
//! component. A reload — or navigating away and back — tears that scope down
//! and starts at `Idle`, with **nothing on screen to say a sweep ever ran**.
//!
//! That is worse here than anywhere else in the app, because nothing else
//! displays `unprotected` for the sweep just fired. core-api's
//! `admin_actions` row has it, and since gap #82 Sweep history on the same
//! screen reads it back, but only once re-read. So an F5 at the wrong
//! moment turns *"these positions may have no stop"* into a blank screen —
//! the exact "reads as nothing happened" failure the screen's own brief bans
//! for `Unreadable`/`Unreachable`, reached through a different door.
//!
//! # The four questions this had to answer
//!
//! The entry deferred this as "its own design question (scope, expiry,
//! cross-tab ownership, and how long a stale report is still trustworthy to
//! display)". The answers, and why:
//!
//! **Scope — `sessionStorage`.** The scenario is "I reloaded and lost the
//! report", which is one tab. `localStorage` would additionally survive
//! closing the browser, which is precisely when a report stops describing
//! anything current: positions move, stops get replaced by hand. Unlike
//! `crate::trading::live_keys` — where a stale entry only makes the next close
//! *reuse* a key, the conservative direction — a stale sweep report is a
//! **claim about account safety**, and the conservative direction there is to
//! forget it. So this one matches `crate::order::persist`, not `live_keys`.
//!
//! **Cross-tab ownership — none needed**, as a consequence: `sessionStorage`
//! is per-tab, so two tabs cannot fight over one entry.
//!
//! **Expiry — none, deliberately.** Dropping an entry after N minutes would
//! recreate the blank screen this module exists to prevent, at the exact
//! moment the operator went to look. The report is kept for the life of the
//! tab.
//!
//! **Trustworthiness — never claimed.** Because there is no expiry, the
//! display carries the weight: a restored report is always rendered under a
//! banner saying it is from an earlier sweep and how long ago, and never as
//! though it were the result of something the operator just did. [`age_note`]
//! is that copy, and it is why [`PersistedSweep`] stores a timestamp at all.
//!
//! Session-tagged like `order::persist`'s entries, so a logout followed by a
//! different login cannot inherit the previous operator's report.

use serde::{Deserialize, Serialize};

use crate::admin::panic::PanicOutcome;

/// Versioned, so an incompatible shape change reads as "nothing stored"
/// rather than an error on a tab that still holds the old shape.
#[cfg(feature = "web")]
const STORAGE_KEY: &str = "capybara.admin.last_sweep.v1";

/// A settled sweep, plus when it settled.
///
/// The outcome is stored whole — including `Unreadable`/`Unreachable`, which
/// are the variants that say the sweep's effect is *unknown*. Persisting only
/// the "successful" ones would restore silence in exactly the cases that most
/// need saying out loud.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersistedSweep {
    pub outcome: PanicOutcome,
    /// Browser wall-clock milliseconds at settle time. Display only — it
    /// feeds [`age_note`] and nothing else, and no decision is taken on it.
    pub at_ms: f64,
    pub session_tag: String,
}

/// The copy shown above a restored report.
///
/// **Never presents it as current.** `now_ms` is the caller's clock; a
/// negative or absurd difference (a clock change between sweeps) degrades to
/// "earlier" rather than printing a nonsense duration, because the point of
/// this line is to stop the operator reading a stale report as fresh, and a
/// visibly broken number would undermine exactly that.
pub fn age_note(at_ms: f64, now_ms: f64) -> String {
    let secs = ((now_ms - at_ms) / 1000.0).floor();
    let when = if !secs.is_finite() || secs < 0.0 {
        "earlier".to_string()
    } else if secs < 60.0 {
        "less than a minute ago".to_string()
    } else if secs < 3600.0 {
        let mins = (secs / 60.0).floor() as i64;
        format!("about {mins} minute(s) ago")
    } else {
        let hours = (secs / 3600.0).floor() as i64;
        format!("about {hours} hour(s) ago")
    };
    format!(
        "This is the last sweep fired from this tab, {when} — not a new one. \
         Positions may have changed since. Firing again starts a real new \
         sweep; it is not a way to re-read this report."
    )
}

/// Serialize for storage. Pure, so it is tested directly.
pub fn serialize(outcome: &PanicOutcome, at_ms: f64, username: Option<&str>) -> String {
    serde_json::to_string(&PersistedSweep {
        outcome: outcome.clone(),
        at_ms,
        session_tag: crate::order::persist::session_tag(username),
    })
    .expect("PersistedSweep always serializes")
}

/// The inverse. `None` for anything unreadable, or an entry belonging to a
/// different authenticated user.
///
/// Reading a foreign or corrupt entry as absent is the fail-safe direction: it
/// leaves the pre-existing blank screen, which is what this module improves
/// on, rather than showing one operator a safety claim produced by another's
/// session.
pub fn deserialize(raw: &str, username: Option<&str>) -> Option<PersistedSweep> {
    let entry: PersistedSweep = serde_json::from_str(raw).ok()?;
    if entry.session_tag != crate::order::persist::session_tag(username) {
        dioxus::logger::tracing::warn!(
            "discarding a persisted sweep report: it belongs to a different \
             authenticated user than the current session"
        );
        return None;
    }
    Some(entry)
}

/// Persist a settled sweep. Called from the settle path, so the entry exists
/// before any reload can happen.
#[cfg(feature = "web")]
pub fn save(outcome: &PanicOutcome, username: Option<&str>) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let Ok(Some(storage)) = window.session_storage() else {
        return;
    };
    let now = js_sys::Date::now();
    // Best-effort, like every other store in this crate: a quota error must
    // not panic a screen that has just run an account-wide sweep.
    let _ = storage.set_item(STORAGE_KEY, &serialize(outcome, now, username));
}

#[cfg(not(feature = "web"))]
pub fn save(_outcome: &PanicOutcome, _username: Option<&str>) {}

/// Read the last sweep back. Called from a post-hydration effect, never a
/// `use_signal` initializer — that would run during the first render and
/// diverge structurally from the server's.
#[cfg(feature = "web")]
pub fn load(username: Option<&str>) -> Option<PersistedSweep> {
    let window = web_sys::window()?;
    let storage = window.session_storage().ok().flatten()?;
    let raw = storage.get_item(STORAGE_KEY).ok().flatten()?;
    deserialize(&raw, username)
}

#[cfg(not(feature = "web"))]
pub fn load(_username: Option<&str>) -> Option<PersistedSweep> {
    None
}

/// The browser clock, for [`age_note`]. Zero off a browser, where nothing
/// renders a restored report anyway.
#[cfg(feature = "web")]
pub fn now_ms() -> f64 {
    js_sys::Date::now()
}

#[cfg(not(feature = "web"))]
pub fn now_ms() -> f64 {
    0.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::admin::panic::{ErrorItem, PanicReport};

    const USER: Option<&str> = Some("alice");

    fn unprotected_sweep() -> PanicOutcome {
        PanicOutcome::Swept(PanicReport {
            unprotected: vec!["BTC-USD.X".to_string()],
            errors: vec![ErrorItem {
                scope: "flatten".into(),
                instrument_id: Some("BTC-USD.X".into()),
                error: "nothing closeable".into(),
            }],
            ..Default::default()
        })
    }

    #[test]
    fn a_settled_sweep_round_trips() {
        // THE property: what survives a reload is the report itself, or the
        // operator is looking at a blank screen after an account-wide sweep.
        let raw = serialize(&unprotected_sweep(), 1_000.0, USER);
        let back = deserialize(&raw, USER).expect("must decode");
        assert_eq!(back.outcome, unprotected_sweep());
        assert_eq!(back.at_ms, 1_000.0);
    }

    #[test]
    fn the_unknown_effect_variants_are_persisted_too() {
        // Persisting only the "successful" outcomes would restore silence in
        // exactly the cases that most need saying out loud.
        for outcome in [PanicOutcome::Unreadable, PanicOutcome::Unreachable] {
            let raw = serialize(&outcome, 0.0, USER);
            assert_eq!(
                deserialize(&raw, USER).expect("must decode").outcome,
                outcome
            );
        }
    }

    #[test]
    fn a_report_from_a_different_user_is_discarded() {
        let raw = serialize(&unprotected_sweep(), 0.0, Some("alice"));
        assert!(deserialize(&raw, Some("mallory")).is_none());
        assert!(deserialize(&raw, Some("alice")).is_some());
    }

    #[test]
    fn garbage_reads_as_nothing_stored() {
        for raw in ["", "not json", "{}", r#"{"outcome":5}"#] {
            assert!(deserialize(raw, USER).is_none(), "{raw:?}");
        }
    }

    #[test]
    fn the_age_note_never_presents_a_restored_report_as_current() {
        let note = age_note(0.0, 120_000.0);
        assert!(note.contains("not a new one"), "{note}");
        assert!(note.contains("2 minute"), "{note}");
        assert!(
            note.contains("may have changed"),
            "a restored report must not imply the account still looks like this: {note}"
        );
        assert!(
            note.contains("real new sweep"),
            "re-firing must not read as a way to refresh this: {note}"
        );
    }

    #[test]
    fn the_age_note_degrades_rather_than_printing_a_nonsense_duration() {
        // A clock change between sweeps must not produce "-3 minute(s) ago",
        // which would undermine the one job this line has.
        for (at, now) in [(1_000.0, 0.0), (f64::NAN, 0.0)] {
            let note = age_note(at, now);
            assert!(note.contains("earlier"), "{note}");
            // No negative duration. Checked as "hyphen-minus followed by a
            // digit" rather than "no dash at all" -- the copy legitimately
            // contains an em dash, which an earlier draft of this assertion
            // tripped over.
            assert!(
                !note
                    .as_bytes()
                    .windows(2)
                    .any(|w| w[0] == b'-' && w[1].is_ascii_digit()),
                "{note}"
            );
        }
    }

    #[test]
    fn the_age_note_scales_past_an_hour() {
        assert!(age_note(0.0, 7_200_000.0).contains("2 hour"));
        assert!(age_note(0.0, 5_000.0).contains("less than a minute"));
    }

    #[test]
    fn the_non_web_storage_pair_is_always_a_no_op() {
        assert!(load(USER).is_none());
        save(&unprotected_sweep(), USER); // must not panic
    }
}
