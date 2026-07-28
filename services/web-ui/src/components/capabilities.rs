//! The deployment badge: which broker this UI is pointed at, and whether
//! trading is armed. Backed by `api::capabilities`
//! (core-api's `GET /capabilities`).
//!
//! Both helpers below fail safe. An error, an expired session, or a mode
//! string this build does not recognize renders "MODE UNKNOWN" in warning
//! styling — never "PAPER". Telling an operator they are on paper when that
//! cannot be proven is the one wrong answer here (CLAUDE.md #7).

use dioxus::prelude::*;

/// Shared badge geometry; the per-mode colors are appended by
/// `mode_badge_class`.
const BADGE_BASE: &str = "rounded px-2 py-0.5 text-xs font-semibold tracking-wide";

/// The badge text for a mode string, or "MODE UNKNOWN" for absent and
/// unrecognized values. Matching is exact and case-sensitive: core-api emits
/// lowercase `paper`/`live`, and anything else is by definition not a mode
/// this build understands.
pub fn mode_badge_label(mode: Option<&str>) -> &'static str {
    match mode {
        Some("paper") => "PAPER",
        Some("live") => "LIVE",
        _ => "MODE UNKNOWN",
    }
}

/// Tailwind classes for the badge. Live is red because it is the state where
/// a mistake costs real money; unknown is amber because it is a warning, not
/// a resting state.
pub fn mode_badge_class(mode: Option<&str>) -> String {
    let color = match mode {
        Some("paper") => "bg-slate-200 text-slate-700",
        Some("live") => "bg-red-100 text-red-800",
        _ => "bg-amber-100 text-amber-800",
    };
    format!("{BADGE_BASE} {color}")
}

/// The banner text when trading is disarmed, or `None` when it is armed or
/// unknown. An unknown state says nothing: claiming trading is disarmed when
/// it may be armed is its own kind of wrong.
pub fn disarmed_notice(submit_enabled: Option<bool>) -> Option<&'static str> {
    match submit_enabled {
        Some(false) => Some(
            "Trading is disarmed on this deployment — order, position, account, \
             and admin endpoints are unavailable.",
        ),
        _ => None,
    }
}

/// The paper/live badge only — no disarmed banner. Takes the mode as a prop
/// rather than fetching it: `NavHeader` (`components/mod.rs`) makes the
/// single `use_server_future(capabilities)` call for the nav and passes the
/// resolved mode down, so rendering the nav fires one `GET /capabilities`
/// request instead of two. `mode: None` (still loading, error, or an
/// unrecognized string) degrades to the unknown badge via `mode_badge_label`
/// / `mode_badge_class` rather than disappearing or guessing "paper".
///
/// The disarmed banner is rendered by `NavHeader`, not here: `ModeBadge` sits
/// inside a `flex` row (`span { class: "ml-auto" }`), so a full-width
/// (`w-full`) banner emitted from inside it would resolve against that
/// content-sized flex item instead of the page, and it would nest a `div`
/// inside a `span`. `NavHeader` renders the banner as a sibling below the
/// `<nav>` element instead, where `w-full` is meaningful. `disarmed_notice`
/// stays the single source of truth for the banner text.
#[component]
pub fn ModeBadge(mode: Option<String>) -> Element {
    rsx! {
        span { class: mode_badge_class(mode.as_deref()), "{mode_badge_label(mode.as_deref())}" }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paper_and_live_have_distinct_labels_and_styles() {
        assert_eq!(mode_badge_label(Some("paper")), "PAPER");
        assert_eq!(mode_badge_label(Some("live")), "LIVE");
        assert_ne!(
            mode_badge_class(Some("paper")),
            mode_badge_class(Some("live"))
        );
        assert!(mode_badge_class(Some("live")).contains("red"));
    }

    #[test]
    fn an_unknown_mode_never_renders_as_paper() {
        // Failing open here would tell an operator they are on paper when we
        // cannot prove it. Unknown must look like a warning, not like paper.
        for unknown in [
            None,
            Some(""),
            Some("sandbox"),
            Some("PAPER"),
            Some("papered"),
        ] {
            assert_eq!(mode_badge_label(unknown), "MODE UNKNOWN", "{unknown:?}");
            assert_ne!(
                mode_badge_class(unknown),
                mode_badge_class(Some("paper")),
                "{unknown:?}"
            );
        }
    }

    #[test]
    fn the_disarmed_notice_appears_only_when_trading_is_off() {
        assert!(disarmed_notice(Some(false)).is_some());
        assert_eq!(disarmed_notice(Some(true)), None);
        // Unknown state: say nothing rather than claim trading is disarmed.
        assert_eq!(disarmed_notice(None), None);
    }
}
