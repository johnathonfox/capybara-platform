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

/// The banner when the order path is armed but reconciliation is off
/// (gap #45). Only on a definite armed-and-off: unknown says nothing.
pub fn reconcile_off_notice(
    submit_enabled: Option<bool>,
    reconcile_enabled: Option<bool>,
) -> Option<&'static str> {
    match (submit_enabled, reconcile_enabled) {
        (Some(true), Some(false)) => Some(
            "Reconciliation is off on this deployment: fills the broker stream misses are \
             not recovered, and unprotected positions are not re-armed.",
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
    /// A connection core-api never rebuilds is among the causes: only a
    /// restart repairs it.
    pub restart: bool,
}

pub const RISK_NOTICE_HEADLINE: &str = "Risk checks degraded on this deployment";
/// Shown when a connection core-api never rebuilds is among the codes: the
/// quote cache's boot connection, or a marketdata pool boot never built. A
/// marketdata pool that exists reconnects on its own (`gap_stats`).
pub const RISK_NOTICE_RESTART: &str =
    "Checked every minute. core-api does not rebuild this connection on its own: restart it once the dependency is reachable.";

/// The banner for core-api's `risk_degraded` codes, or `None` when nothing is
/// reported. Loading and errors say nothing here: the strip already reads
/// MODE UNKNOWN then, the same rule as [`mfa_bypass_active`]. An unknown code
/// is shown verbatim, never dropped, because a newer core-api naming a
/// dependency this build does not know is still telling the operator
/// something is off.
///
/// Each line says exactly what stops being refused. Operator orders over the
/// overnight-gap budget are always allowed with a warning; what a lost
/// statistics dependency changes is that BOT equity entries over budget stop
/// being refused. Losing the quote cache does not: since `F-22` the check
/// prices a bot's market entry from the risk quote, which is Alpaca's REST
/// quote when the cache is gone (and the cache carries no equity quotes in
/// any case), so it costs quote freshness, not the check, and is amber. On a
/// disarmed host there is no order path, and the cache only feeds
/// protective-stop placement.
pub fn risk_degraded_notice(view: Option<&CapabilitiesView>) -> Option<RiskNotice> {
    let view = view?;
    let codes = &view.risk_degraded;
    if codes.is_empty() {
        return None;
    }
    let armed = view.submit_enabled;
    let mut severe = false;
    let mut restart = false;
    let lines = codes
        .iter()
        .map(|code| match code.as_str() {
            "gap_stats" => {
                severe = true;
                "Overnight gap statistics unreachable: bot equity entries over the \
                 overnight-gap budget are no longer refused (operator orders are always \
                 allowed with a warning). Rechecked every minute; this clears on its own \
                 once the marketdata database answers."
                    .to_string()
            }
            "gap_stats_unconnected" => {
                severe = true;
                restart = true;
                "Overnight gap statistics not connected since core-api started: bot equity \
                 entries over the overnight-gap budget are not refused (operator orders are \
                 always allowed with a warning)."
                    .to_string()
            }
            "gap_stats_stale" => {
                severe = true;
                "No instrument has current overnight gap statistics (computed in the last \
                 30 days from 100+ gaps): the overnight-gap check answers Unknown for every \
                 equity, so bot entries over budget are not refused. Where the gap-stats \
                 CronJob is enabled (the paper host) it refreshes them weeknights at 20:40 ET \
                 and clears this; elsewhere run tools/backfill --equities --resume --days \
                 1095, then tools/gap-stats."
                    .to_string()
            }
            "quote_cache" if armed => {
                restart = true;
                "Streaming quote cache unavailable: risk quotes use Alpaca's REST quote only \
                 (expect more stale-quote rejections, crypto especially). The overnight-gap \
                 check prices a bot's market entry from that same quote, so it still applies."
                    .to_string()
            }
            "quote_cache" => {
                restart = true;
                "Streaming quote cache unavailable: protective-stop placement uses Alpaca's \
                 REST quote only."
                    .to_string()
            }
            // Risk keeps a quote (the account default's), so this is not
            // severe; the operator should know the pinned tape is not the one
            // in use.
            "quote_feed" => "Pinned equity quote feed refused by Alpaca (ALPACA_QUOTE_FEED): \
                 equity quotes come from the account's default feed instead, and the ticket \
                 says so. Risk checks still have a quote. Check the account's market-data \
                 plan. This clears 30 minutes after the last refused read."
                .to_string(),
            other => {
                severe = true;
                format!("Unrecognized degraded dependency: {other}")
            }
        })
        .collect();
    Some(RiskNotice {
        lines,
        severe,
        restart,
    })
}

/// What `/system` says about the risk dependencies when none is degraded:
/// "answering" only for one core-api says it checked. A dependency this
/// deployment never built (a disarmed host builds no marketdata pool) is
/// "not checked", and an older core-api that does not say which it checks
/// gets no health claim at all.
pub fn risk_dependency_summary(view: &CapabilitiesView) -> Vec<String> {
    let Some(checked) = &view.risk_checked else {
        return vec![
            "No degraded dependency reported. This core-api does not say which it checks."
                .to_string(),
        ];
    };
    let has = |dep: &str| checked.iter().any(|c| c == dep);
    let quote = if has("quote_cache") {
        "Quote cache answering."
    } else {
        "Quote cache not checked on this deployment."
    };
    let gap = if has("gap_stats") {
        "Gap statistics answering."
    } else if !view.submit_enabled {
        "Gap statistics not checked: a disarmed deployment builds no marketdata connection."
    } else {
        "Gap statistics not checked on this deployment."
    };
    vec![quote.to_string(), gap.to_string()]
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
            risk_checked: Some(vec!["quote_cache".into(), "gap_stats".into()]),
            reconcile_enabled: Some(true),
        }
    }

    #[test]
    fn the_reconcile_notice_shows_only_when_armed_and_definitely_off() {
        assert!(reconcile_off_notice(Some(true), Some(false)).is_some());
        for (s, r) in [
            (Some(true), Some(true)),
            (Some(true), None),
            (Some(false), Some(false)),
            (None, Some(false)),
            (None, None),
        ] {
            assert_eq!(reconcile_off_notice(s, r), None, "{s:?} {r:?}");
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
    fn missing_gap_stats_says_bot_entries_are_no_longer_refused() {
        let n = risk_degraded_notice(Some(&degraded(&["gap_stats"]))).unwrap();
        assert!(n.severe);
        // The pool exists and reconnects on its own: no restart is asked for.
        assert!(!n.restart);
        assert!(n.lines[0].contains("clears on its own"));
        assert_eq!(n.lines.len(), 1);
        assert!(n.lines[0]
            .contains("bot equity entries over the overnight-gap budget are no longer refused"));
        // Never implies operator orders were being refused.
        assert!(n.lines[0].contains("operator orders are always allowed"));
    }

    #[test]
    fn answering_is_claimed_only_for_what_core_api_checked() {
        assert_eq!(
            risk_dependency_summary(&view(false)),
            ["Quote cache answering.", "Gap statistics answering."]
        );
        let disarmed = CapabilitiesView {
            submit_enabled: false,
            risk_checked: Some(vec!["quote_cache".into()]),
            ..view(false)
        };
        let lines = risk_dependency_summary(&disarmed);
        assert_eq!(lines[0], "Quote cache answering.");
        assert!(
            lines[1].starts_with("Gap statistics not checked"),
            "{lines:?}"
        );
        let none = CapabilitiesView {
            risk_checked: Some(vec![]),
            ..view(false)
        };
        assert!(risk_dependency_summary(&none)
            .iter()
            .all(|l| l.contains("not checked")));
        // An older core-api: no health claim at all.
        let older = CapabilitiesView {
            risk_checked: None,
            ..view(false)
        };
        let lines = risk_dependency_summary(&older);
        assert_eq!(lines.len(), 1);
        assert!(!lines[0].contains("answering"), "{lines:?}");
    }

    #[test]
    fn gap_stats_never_connected_needs_a_restart() {
        let n = risk_degraded_notice(Some(&degraded(&["gap_stats_unconnected"]))).unwrap();
        assert!(n.severe && n.restart);
        assert!(n.lines[0].contains("not connected since core-api started"));
        assert!(n.lines[0].contains("operator orders are always allowed"));
    }

    /// Risk keeps a quote when the pinned feed is refused, so it is amber,
    /// says what is in use instead, and needs no restart.
    #[test]
    fn a_refused_quote_feed_is_amber_and_names_the_fallback() {
        let n = risk_degraded_notice(Some(&degraded(&["quote_feed"]))).unwrap();
        assert!(!n.severe && !n.restart);
        assert!(
            n.lines[0].contains("account's default feed"),
            "{:?}",
            n.lines
        );
        assert!(!n.lines[0].contains("Unrecognized"), "{:?}", n.lines);
    }

    #[test]
    fn stale_stats_are_severe_but_a_restart_does_not_fix_them() {
        let n = risk_degraded_notice(Some(&degraded(&["gap_stats_stale"]))).unwrap();
        assert!(n.severe);
        assert!(!n.restart, "running the stats job fixes it, not a restart");
        assert!(n.lines[0].contains("gap-stats CronJob"));
        assert!(n.lines[0].contains("tools/backfill --equities"));
    }

    /// Since `F-22` the gap check prices a bot's market entry from the risk
    /// quote, which falls back to Alpaca's REST quote, so losing the cache
    /// switches no check off: amber, armed or not, and a restart fixes it.
    #[test]
    fn a_missing_quote_cache_is_amber_and_keeps_the_gap_check() {
        let n = risk_degraded_notice(Some(&degraded(&["quote_cache"]))).unwrap();
        assert!(!n.severe && n.restart);
        assert!(n.lines[0].contains("REST quote only"));
        assert!(n.lines[0].contains("bot's market entry"));
        assert!(n.lines[0].contains("still applies"), "{:?}", n.lines);
        assert!(!n.lines[0].contains("not refused"), "{:?}", n.lines);
        let disarmed = CapabilitiesView {
            submit_enabled: false,
            ..degraded(&["quote_cache"])
        };
        let n = risk_degraded_notice(Some(&disarmed)).unwrap();
        assert!(!n.severe);
        assert!(n.lines[0].contains("protective-stop placement"));
        assert!(
            !n.lines[0].contains("stale-quote rejections"),
            "no order path to reject"
        );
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
