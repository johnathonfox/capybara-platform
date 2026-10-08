//! The deployment badge: which broker this UI is pointed at, and whether
//! trading is armed. Backed by `api::capabilities`
//! (core-api's `GET /capabilities`).
//!
//! Both helpers below fail safe. An error, an expired session, or a mode
//! string this build does not recognize renders "MODE UNKNOWN" in warning
//! styling — never "PAPER". Telling an operator they are on paper when that
//! cannot be proven is the one wrong answer here (CLAUDE.md #7).

use dioxus::prelude::*;

use crate::api::{capabilities, CapabilitiesView};

/// The one `GET /capabilities` fetch a protected page makes, shared by every
/// component that needs it (B5-BL3).
///
/// Before this existed, `NavHeader` and each screen that wanted
/// `submit_enabled` or `admin_available` called `use_resource(capabilities)`
/// independently — Dioxus resources are per-component-instance, so mounting
/// both fired two identical authenticated GETs. Confirmed at the wire during
/// the SP3-B5 live run: `/api/capabilities` twice, ~20 ms apart, on every
/// mount of `/admin/panic`.
///
/// Harmless as a pair of cheap reads. Filed and fixed because it is the shape
/// that becomes a request storm the moment either copy gains a restart
/// trigger, and because two independent resources can disagree transiently —
/// `NavHeader` can be showing PAPER off one response while a screen gates a
/// control off the other.
pub type CapabilitiesResource = Resource<Result<CapabilitiesView, ServerFnError>>;

/// Create the shared resource and publish it. Called **once**, by
/// `crate::auth::RequireAuth`, which is the layout wrapping every protected
/// route and is not remounted by navigating between them.
///
/// Refetched every [`CAPABILITIES_REFRESH_MS`] (security review, 2026-10-08).
/// Going live is a values-file promotion of the same host and origin
/// (CLAUDE.md #7), and sessions survive the pod restart, so a tab fetched once
/// would keep saying PAPER (on the strip, the Place button and the strategy
/// activation confirm) against a core-api that now sends real orders. A
/// resource keeps its last value while it refetches, so the strip does not
/// flicker; a failed refetch reads as MODE UNKNOWN, never PAPER.
pub fn provide_capabilities() -> CapabilitiesResource {
    let tick = crate::components::ui::use_tick(CAPABILITIES_REFRESH_MS);
    let caps = use_resource(move || async move {
        let _ = tick();
        capabilities().await
    });
    use_context_provider(|| caps)
}

/// How often the shared capabilities resource is re-read.
pub const CAPABILITIES_REFRESH_MS: u32 = 60_000;

/// Read the shared resource.
///
/// **Only valid under `RequireAuth`.** `use_context` panics when nothing has
/// provided the value, which is deliberate: a component that needs
/// capabilities but is not behind the auth guard would be making an
/// authenticated request from an unauthenticated page, and failing loudly at
/// development time is better than silently firing a second fetch. Every
/// consumer today (`NavHeader`, `screens::trading`, `screens::admin_panic`)
/// sits inside that guard; `/login`, the only route outside it, renders none
/// of them.
pub fn use_capabilities() -> CapabilitiesResource {
    use_context()
}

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

/// Whether to warn that logins are skipping their second factor.
///
/// Rendered only on a definite `true`. An unresolved or errored fetch already
/// surfaces beside it as "MODE UNKNOWN", so a second unknown-state badge would
/// be noise rather than information.
pub fn mfa_bypass_active(view: Option<&CapabilitiesView>) -> bool {
    view.is_some_and(|v| v.mfa_bypass)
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

/// What the "risk checks degraded" banner says (gap #47).
#[derive(Debug, Clone, PartialEq)]
pub struct RiskNotice {
    pub lines: Vec<String>,
    /// A risk check is OFF (red), rather than running on a weaker input
    /// (amber).
    pub severe: bool,
}

pub const RISK_NOTICE_HEADLINE: &str =
    "Risk checks degraded on this deployment (since core-api started)";
pub const RISK_NOTICE_FOOTER: &str =
    "core-api does not reconnect these on its own: restart it once the dependency is reachable.";

/// The banner for core-api's `risk_degraded` codes, or `None` when nothing is
/// reported. Loading and errors say nothing here: the strip already reads
/// MODE UNKNOWN then, the same rule as [`mfa_bypass_active`]. An unknown code
/// is shown verbatim, never dropped, because a newer core-api naming a
/// dependency this build does not know is still telling the operator
/// something is off.
pub fn risk_degraded_notice(view: Option<&CapabilitiesView>) -> Option<RiskNotice> {
    let codes = &view?.risk_degraded;
    if codes.is_empty() {
        return None;
    }
    let mut severe = false;
    let lines = codes
        .iter()
        .map(|code| match code.as_str() {
            "gap_stats" => {
                severe = true;
                "Overnight gap statistics unavailable: the overnight-gap check is not \
                 applied, so equity orders that would breach it are allowed, bots included."
                    .to_string()
            }
            "quote_cache" => "Streaming quote cache unavailable: risk quotes use Alpaca's \
                 REST quote only. Expect more stale-quote rejections (crypto especially), \
                 and market orders cannot be sized for the overnight-gap check."
                .to_string(),
            other => {
                severe = true;
                format!("Unrecognized degraded dependency: {other}")
            }
        })
        .collect();
    Some(RiskNotice { lines, severe })
}

/// The paper/live badge only — no disarmed banner. Takes the mode as a prop
/// rather than fetching it: `NavHeader` (`components/mod.rs`) makes the
/// single `use_resource(capabilities)` call for the nav and passes the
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

/// Shown on every page while `AUTH_DEV_BYPASS_MFA` is active.
///
/// Red, and beside the mode badge, because the whole point of the flag is that
/// it is easy to leave on. A bypass nobody can see is one that outlives the
/// afternoon it was needed for.
#[component]
pub fn MfaBypassBadge() -> Element {
    rsx! {
        span {
            class: "{BADGE_BASE} bg-red-100 text-red-800",
            title: "AUTH_DEV_BYPASS_MFA is set: logins are not verifying TOTP",
            "MFA BYPASSED"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(mfa_bypass: bool) -> CapabilitiesView {
        CapabilitiesView {
            submit_enabled: true,
            admin_available: true,
            mode: "paper".to_string(),
            mfa_bypass,
            risk_degraded: vec![],
        }
    }

    fn degraded(codes: &[&str]) -> CapabilitiesView {
        CapabilitiesView {
            risk_degraded: codes.iter().map(|c| c.to_string()).collect(),
            ..view(false)
        }
    }

    #[test]
    fn no_risk_notice_when_nothing_is_reported_or_the_read_failed() {
        assert_eq!(risk_degraded_notice(None), None);
        assert_eq!(risk_degraded_notice(Some(&view(false))), None);
    }

    #[test]
    fn missing_gap_stats_is_severe_and_names_bots() {
        let n = risk_degraded_notice(Some(&degraded(&["gap_stats"]))).unwrap();
        assert!(n.severe);
        assert_eq!(n.lines.len(), 1);
        assert!(n.lines[0].contains("overnight-gap check is not applied"));
        assert!(n.lines[0].contains("bots included"));
    }

    #[test]
    fn a_missing_quote_cache_alone_is_a_warning() {
        let n = risk_degraded_notice(Some(&degraded(&["quote_cache"]))).unwrap();
        assert!(!n.severe);
        assert!(n.lines[0].contains("REST quote only"));
        let both = risk_degraded_notice(Some(&degraded(&["quote_cache", "gap_stats"]))).unwrap();
        assert!(both.severe);
        assert_eq!(both.lines.len(), 2);
    }

    #[test]
    fn an_unknown_code_is_shown_verbatim_never_dropped() {
        let n = risk_degraded_notice(Some(&degraded(&["asset_cache"]))).unwrap();
        assert!(n.severe);
        assert_eq!(n.lines, ["Unrecognized degraded dependency: asset_cache"]);
    }

    /// An older core-api has no `risk_degraded`: that decodes as nothing
    /// reported, never as a failure that would flip the strip to MODE UNKNOWN.
    #[test]
    fn a_payload_without_risk_degraded_still_decodes() {
        let v: CapabilitiesView = serde_json::from_str(
            r#"{"submit_enabled":true,"admin_available":false,"mode":"paper","mfa_bypass":false}"#,
        )
        .unwrap();
        assert!(v.risk_degraded.is_empty());
        let v: CapabilitiesView = serde_json::from_str(
            r#"{"submit_enabled":true,"admin_available":false,"mode":"paper","risk_degraded":["gap_stats"]}"#,
        )
        .unwrap();
        assert_eq!(v.risk_degraded, ["gap_stats"]);
    }

    #[test]
    fn the_bypass_badge_shows_only_on_a_definite_yes() {
        assert!(mfa_bypass_active(Some(&view(true))));
        assert!(!mfa_bypass_active(Some(&view(false))));
    }

    /// An unresolved or errored fetch already surfaces as "MODE UNKNOWN"
    /// beside it, so this stays quiet rather than adding a second unknown.
    #[test]
    fn an_unresolved_fetch_does_not_claim_a_bypass() {
        assert!(!mfa_bypass_active(None));
    }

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
