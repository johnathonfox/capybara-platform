//! **The banner for strategies that should be running but are not** — R-BL6.
//!
//! # The gap this closes
//!
//! A strategy can be `approved` + `active` in the registry with nothing
//! actually running. Every screen that lists strategies reads the *registry*,
//! so all of them cheerfully show it as active — the pointer is set, the status
//! is right, and there is nothing anywhere to contradict it. The operator's
//! only signal that a bot is dead is that it stops trading, which is exactly
//! the signal you cannot see.
//!
//! # Why it renders from the drift fetch, not from a row
//!
//! Same reason as [`crate::components::unresolved_keys`]: a warning attached to
//! a table row disappears when the row does. A never-deployed strategy has no
//! pod, no orders and no positions, so a warning hung off any of those would be
//! invisible in precisely the case it exists for. This reads
//! `GET /strategies/drift`, which enumerates from the POINTER, and renders
//! whatever comes back.
//!
//! # A failed read is not a clean bill of health
//!
//! core-api answers 500 rather than an empty list when the drift query fails,
//! and this banner keeps that distinction: [`DriftBanner`] renders a distinct
//! "could not check" state. Rendering an error as silence would print a green
//! safety claim built on a database failure — the B5 Critical, exactly.

use dioxus::prelude::*;

use crate::api::{DriftRow, DriftView};

/// What one drifted strategy means, in the operator's terms.
///
/// Pure so the copy is unit-tested rather than read off a rendered page — the
/// rsx test harness cannot reach anything behind `RequireAuth` anyway.
///
/// Each kind gets its own sentence because each has a different fix: nothing
/// was ever deployed, something died, or something is running the wrong thing.
/// A single "not healthy" string would make the operator go and find out which,
/// which is the work the alarm is supposed to have already done.
pub fn drift_summary(row: &DriftRow) -> String {
    let v = row.active_version;
    let id = &row.strategy_id;
    match row.kind.as_str() {
        "never_deployed" => format!(
            "{id} v{v} is active but has never reported in — nothing was ever deployed for it."
        ),
        "stale" => {
            let age = row
                .last_beat_age_secs
                .map(|s| format!(" Last seen {}.", humanise_age(s)))
                .unwrap_or_default();
            format!("{id} v{v} is active but stopped reporting — its process is gone.{age}")
        }
        "wrong_version" => match row.reported_version {
            Some(r) => format!(
                "{id} should be running v{v} but reports v{r} — it has not picked up the activation."
            ),
            None => format!(
                "{id} should be running v{v} but reports that it is idle — it has not picked up the activation."
            ),
        },
        // An unknown kind is still shown. A new server-side kind must not
        // silently vanish from the operator's view just because this build
        // predates it -- a drift the UI drops is the same defect as a drift the
        // server never reported.
        other => format!("{id} v{v} is not confirmed running ({other})."),
    }
}

/// Coarse, human age. Deliberately not precise: the number that matters is
/// "longer than the threshold", and a spurious-looking `181s` invites arguing
/// with the alarm rather than acting on it.
pub(crate) fn humanise_age(secs: i64) -> String {
    match secs {
        s if s < 120 => format!("{s}s ago"),
        s if s < 7_200 => format!("{}m ago", s / 60),
        s => format!("{}h ago", s / 3_600),
    }
}

/// Headline for the banner. Separate from the per-row copy so the count and the
/// detail cannot drift apart.
pub fn drift_headline(n: usize) -> String {
    if n == 1 {
        "1 active strategy is not running".to_string()
    } else {
        format!("{n} active strategies are not running")
    }
}

/// The banner. Renders nothing when everything active is confirmed running —
/// silence here is earned, because the server enumerates from the pointer.
#[component]
pub fn DriftBanner(view: Option<Result<DriftView, String>>) -> Element {
    match view {
        // Still loading: say nothing rather than flash a false all-clear.
        None => rsx! {},
        Some(Err(_)) => rsx! {
            div {
                class: "w-full bg-amber-50 px-6 py-2 text-sm text-amber-900",
                role: "status",
                "Could not check whether active strategies are running. This is not a clear result — it is unknown."
            }
        },
        Some(Ok(v)) if v.drifted.is_empty() => rsx! {},
        Some(Ok(v)) => rsx! {
            div {
                class: "w-full border-l-4 border-red-500 bg-red-50 px-6 py-3 text-sm text-red-900",
                role: "alert",
                p { class: "font-semibold", "{drift_headline(v.drifted.len())}" }
                ul { class: "mt-1 list-disc pl-5 space-y-0.5",
                    for row in v.drifted.iter() {
                        li { key: "{row.strategy_id}", "{drift_summary(row)}" }
                    }
                }
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(kind: &str, reported: Option<i32>, age: Option<i64>) -> DriftRow {
        DriftRow {
            strategy_id: "btc-reversion-v1".into(),
            active_version: 3,
            reported_version: reported,
            last_beat_age_secs: age,
            kind: kind.into(),
        }
    }

    /// Each kind must read differently, because each has a different fix.
    #[test]
    fn the_three_kinds_produce_distinct_copy() {
        let never = drift_summary(&row("never_deployed", None, None));
        let stale = drift_summary(&row("stale", Some(3), Some(600)));
        let wrong = drift_summary(&row("wrong_version", Some(2), Some(10)));
        assert!(never.contains("never reported in"), "{never}");
        assert!(stale.contains("stopped reporting"), "{stale}");
        assert!(wrong.contains("not picked up"), "{wrong}");
        assert_ne!(never, stale);
        assert_ne!(stale, wrong);
    }

    /// A pod reporting idle against an active pointer must not render as "v?"
    /// or drop the sentence — it is a real disagreement with its own wording.
    #[test]
    fn a_wrong_version_with_no_reported_version_reads_as_idle() {
        let s = drift_summary(&row("wrong_version", None, Some(10)));
        assert!(s.contains("idle"), "{s}");
        assert!(
            s.contains("v3"),
            "must still name the version it should run: {s}"
        );
    }

    /// A kind this build has never heard of is still shown. A drift the UI
    /// drops is the same defect as a drift the server never reported.
    #[test]
    fn an_unknown_kind_is_still_surfaced() {
        let s = drift_summary(&row("some_future_kind", None, None));
        assert!(s.contains("not confirmed running"), "{s}");
        assert!(s.contains("some_future_kind"), "{s}");
    }

    #[test]
    fn the_headline_agrees_with_the_count() {
        assert_eq!(drift_headline(1), "1 active strategy is not running");
        assert!(drift_headline(3).starts_with("3 active strategies"));
    }

    #[test]
    fn age_is_coarse_not_precise() {
        assert_eq!(humanise_age(45), "45s ago");
        assert_eq!(humanise_age(600), "10m ago");
        assert_eq!(humanise_age(7_200), "2h ago");
    }
}
