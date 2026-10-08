//! `/system` (gap #46): platform health for this deployment, from core-api's
//! fan-out of every service's own `/readyz`, plus what other reads already
//! know (order path, risk dependencies, bots).
//!
//! Readiness is not "working": a ready feed handler may be producing nothing,
//! and the footnote says what is not probed. A failed read is never a clean
//! bill of health.

use dioxus::prelude::*;

use crate::api::{ClockSummaryView, ServiceHealthRow, SystemHealthView};
use crate::components::ui::{chip_class, Tone};

#[derive(Debug, Clone, PartialEq)]
pub enum PageState {
    Loading,
    /// core-api itself stopped answering while the page was open.
    CoreApiDown,
    /// core-api answered, but not with health (a 403, a 404 from an older
    /// core-api, a decode failure).
    Unavailable,
    Ready {
        view: SystemHealthView,
        /// Only core-api's own row: no targets configured.
        unconfigured: bool,
    },
}

pub fn page_state(r: Option<&Result<SystemHealthView, ServerFnError>>) -> PageState {
    match r {
        None => PageState::Loading,
        Some(Err(e)) if e.to_string().contains("could not reach core-api") => {
            PageState::CoreApiDown
        }
        Some(Err(_)) => PageState::Unavailable,
        Some(Ok(v)) => PageState::Ready {
            unconfigured: v.overall == "unconfigured",
            view: v.clone(),
        },
    }
}

/// `(tone, label, subtitle)` for a service's status.
pub fn status_copy(status: &str) -> (Tone, &'static str, Option<&'static str>) {
    match status {
        "ready" => (Tone::Good, "Serving", None),
        "waiting_for_dependency" => (Tone::Warn, "Waiting for a dependency", None),
        "boot_failed" => (Tone::Bad, "Boot failed: restart needed", None),
        "clock_skew" => (Tone::Bad, "Clock skewed: out of rotation", None),
        "unreachable" => (
            Tone::Bad,
            "Not answering",
            Some("no pod answered: not running, crash-looping, or not scheduled"),
        ),
        "timeout" => (Tone::Bad, "Timed out", None),
        "unrecognized" => (Tone::Warn, "Unrecognized answer", None),
        _ => (Tone::Warn, "Unknown status", None),
    }
}

pub fn overall_copy(overall: &str) -> (Tone, &'static str) {
    match overall {
        "ok" => (Tone::Good, "All serving"),
        "warn" => (Tone::Warn, "Needs a look"),
        "bad" => (Tone::Bad, "Something is down"),
        "unconfigured" => (Tone::Neutral, "Only core-api checked"),
        _ => (Tone::Warn, "Unknown"),
    }
}

/// The one clock line for the page.
pub fn clock_line(c: &ClockSummaryView) -> String {
    let worst = c.worst_state.as_deref().unwrap_or("unreported");
    let mut out = match (c.max_abs_offset_ms, c.threshold_ms) {
        (Some(o), Some(t)) => {
            format!("Clock: worst {worst}, largest offset {o} ms of a {t} ms limit")
        }
        (Some(o), None) => format!("Clock: worst {worst}, largest offset {o} ms"),
        _ => format!("Clock: worst {worst}, no offset reported"),
    };
    if c.any_skew_building {
        out.push_str(". A skew is building on at least one service");
    }
    out.push('.');
    out
}

/// Muted per-card clock detail.
pub fn card_clock(r: &ServiceHealthRow) -> Option<(bool, String)> {
    let c = r.clock.as_ref()?;
    let offset = c
        .offset_ms
        .map(|o| format!("{o:+} ms"))
        .unwrap_or_else(|| "no sample".into());
    let mut text = match c.state.as_str() {
        "ok" => format!("clock ok · {offset}"),
        "unknown" => "clock unverified (no NTP sample yet)".to_string(),
        "stale" => format!("clock sample stale · {offset}"),
        "skewed" => format!("clock skewed · {offset}"),
        other => format!("clock {other} · {offset}"),
    };
    if let (Some(n), Some(m)) = (c.skewed_streak, c.skew_streak_required) {
        if n > 0 && c.state != "skewed" {
            text.push_str(&format!(" · skew building: {n} of {m}"));
        }
    }
    let warn = c.state != "ok" || c.skewed_streak.unwrap_or(0) > 0;
    Some((warn, text))
}

#[component]
pub fn SystemHealth() -> Element {
    let mut res = crate::components::system_health::use_system_health();
    // While this page is open, re-read every 15s (the nav dot shares it).
    let tick = crate::components::ui::use_tick(15_000);
    let mut first = use_signal(|| true);
    use_effect(move || {
        let _ = tick();
        if *first.peek() {
            first.set(false);
            return;
        }
        res.restart();
    });
    let caps = crate::components::capabilities::use_capabilities();
    let caps_view = caps().and_then(|r| r.ok());
    let drift = use_resource(crate::api::strategy_drift);
    let state = page_state(res().as_ref());
    rsx! {
        div { class: "min-w-0",
            div { class: "mx-auto max-w-6xl p-6",
                h1 { class: "mb-4 text-2xl font-bold tracking-tight text-slate-900", "System" }
                crate::components::system_panel::SystemPanel {}
                HealthBody { state }
                section { class: "mt-6 grid gap-4 md:grid-cols-2",
                    div { class: "rounded-xl border border-slate-200 bg-white p-4",
                        h2 { class: "mb-1 text-sm font-semibold text-slate-800", "core-api risk dependencies" }
                        match crate::components::capabilities::risk_degraded_notice(caps_view.as_ref()) {
                            Some(n) => rsx! {
                                ul { class: "list-disc pl-5 text-sm text-red-800",
                                    for line in n.lines.iter() { li { key: "{line}", "{line}" } }
                                }
                            },
                            None if caps_view.is_some() => rsx! {
                                ul { class: "space-y-0.5 text-sm text-slate-600",
                                    for line in caps_view.as_ref().map(crate::components::capabilities::risk_dependency_summary).unwrap_or_default() {
                                        li { key: "{line}", "{line}" }
                                    }
                                }
                            },
                            None => rsx! { p { class: "text-sm text-amber-800", "Could not check." } },
                        }
                    }
                    div { class: "rounded-xl border border-slate-200 bg-white p-4",
                        h2 { class: "mb-1 text-sm font-semibold text-slate-800", "Bots" }
                        match drift() {
                            None => rsx! { p { class: "text-sm text-slate-500", "Checking…" } },
                            Some(Err(_)) => rsx! { p { class: "text-sm text-amber-800", "Could not check bots." } },
                            Some(Ok(d)) if d.drifted.is_empty() => rsx! {
                                p { class: "text-sm text-slate-600", "No active strategy is drifting." }
                            },
                            Some(Ok(d)) => rsx! {
                                Link { class: "text-sm font-medium text-red-800 hover:underline", to: crate::app::Route::StrategyFactory {},
                                    "{crate::components::strategy_drift::drift_headline(d.drifted.len())}"
                                }
                            },
                        }
                    }
                }
                p { class: "mt-6 text-xs text-slate-500",
                    "Ready does not mean armed or working: idea-scout and bank-sync serve health while disarmed, and feed and writer loops are not reflected. Not probed: Postgres (the trading database is proven by your session), the marketdata database, Redis and Redpanda. bot-runtime is not listed: see Bots."
                }
            }
        }
    }
}

#[component]
pub fn HealthBody(state: PageState) -> Element {
    match state {
        PageState::Loading => rsx! {
            p { class: "text-sm text-slate-500", role: "status", "Checking platform health…" }
        },
        PageState::CoreApiDown => rsx! {
            p { class: "rounded-md bg-red-50 p-3 text-sm font-semibold text-red-900", role: "alert",
                "core-api stopped answering while this page was open."
            }
        },
        PageState::Unavailable => rsx! {
            p { class: "rounded-md bg-amber-50 p-3 text-sm text-amber-900", role: "status",
                "Platform health unavailable. This is not a clean bill of health."
            }
        },
        PageState::Ready { view, unconfigured } => {
            let (tone, label) = overall_copy(&view.overall);
            rsx! {
                div { class: "mb-3 flex flex-wrap items-center gap-3",
                    h2 { class: "text-base font-semibold text-slate-900", "Platform health · this deployment" }
                    span { class: chip_class(tone), "{label}" }
                    span { class: "text-xs text-slate-500", "checked {crate::components::ui::format_et(view.checked_at_ns)}" }
                }
                if unconfigured {
                    p { class: "mb-3 text-sm text-slate-600",
                        "No other services are configured for probing here (SYSTEM_HEALTH_TARGETS), so only core-api is shown."
                    }
                }
                p { class: "mb-3 text-sm text-slate-700",
                    "{clock_line(&view.clock_summary)} "
                    span { class: "text-xs text-slate-500", "Pods on one host share a clock; differences between rows are NTP sample noise." }
                }
                div { class: "grid gap-3 sm:grid-cols-2 lg:grid-cols-3",
                    for r in view.services.iter() {
                        {
                            let (tone, label, sub) = status_copy(&r.status);
                            let clock = card_clock(r);
                            rsx! {
                                div { key: "{r.name}", class: "rounded-xl border border-slate-200 bg-white p-3",
                                    div { class: "flex items-center justify-between gap-2",
                                        span { class: "font-mono text-sm font-semibold text-slate-900", "{r.name}" }
                                        span { class: chip_class(tone), "{label}" }
                                    }
                                    if let Some(s) = sub { p { class: "mt-1 text-xs text-slate-500", "{s}" } }
                                    if r.name_mismatch {
                                        p { class: "mt-1 text-xs text-amber-800",
                                            "answered as {r.reported_service.clone().unwrap_or_default()}"
                                        }
                                    }
                                    if let Some((warn, text)) = clock {
                                        p { class: if warn { "mt-1 text-xs text-amber-800" } else { "mt-1 text-xs text-slate-500" }, "{text}" }
                                    }
                                    if !r.reports_dependencies && r.status == "ready" {
                                        p { class: "mt-1 text-xs text-slate-500", "process only: does not show whether its feed or loop is working" }
                                    }
                                    if let Some(ms) = r.latency_ms {
                                        p { class: "mt-1 text-xs text-slate-400", "answered in {ms} ms" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(overall: &str, services: Vec<ServiceHealthRow>) -> SystemHealthView {
        SystemHealthView {
            checked_at_ns: 1,
            probe_timeout_ms: 2000,
            overall: overall.into(),
            clock_summary: Default::default(),
            services,
        }
    }

    #[test]
    fn page_state_separates_core_api_down_from_unavailable() {
        assert_eq!(page_state(None), PageState::Loading);
        assert_eq!(
            page_state(Some(&Err(ServerFnError::new("could not reach core-api")))),
            PageState::CoreApiDown
        );
        assert_eq!(
            page_state(Some(&Err(ServerFnError::new("system health unavailable")))),
            PageState::Unavailable
        );
        assert!(matches!(
            page_state(Some(&Ok(view("unconfigured", vec![])))),
            PageState::Ready {
                unconfigured: true,
                ..
            }
        ));
    }

    #[test]
    fn every_status_has_copy_and_only_ready_is_green() {
        for s in [
            "ready",
            "waiting_for_dependency",
            "boot_failed",
            "clock_skew",
            "unreachable",
            "timeout",
            "unrecognized",
            "new",
        ] {
            let (tone, label, _) = status_copy(s);
            assert!(!label.is_empty());
            assert_eq!(tone == Tone::Good, s == "ready", "{s}");
        }
    }

    #[test]
    fn the_clock_line_and_card_detail_read_plainly() {
        let c = ClockSummaryView {
            worst_state: Some("ok".into()),
            max_abs_offset_ms: Some(12),
            threshold_ms: Some(250),
            any_skew_building: true,
        };
        let line = clock_line(&c);
        assert!(line.contains("12 ms of a 250 ms limit"), "{line}");
        assert!(line.contains("skew is building"), "{line}");
        let row: ServiceHealthRow = serde_json::from_str(
            r#"{"name":"gateway","status":"ready","clock":{"state":"unknown"}}"#,
        )
        .unwrap();
        let (warn, text) = card_clock(&row).unwrap();
        assert!(warn && text.contains("unverified"), "{text}");
    }

    #[test]
    fn a_row_with_missing_optional_fields_decodes() {
        let v: SystemHealthView = serde_json::from_str(
            r#"{"checked_at_ns":1,"probe_timeout_ms":2000,"overall":"bad","clock_summary":{},
               "services":[{"name":"scanner","status":"unreachable"}]}"#,
        )
        .unwrap();
        assert_eq!(v.services[0].status, "unreachable");
        assert!(v.services[0].clock.is_none());
    }

    #[test]
    fn core_api_down_is_an_alert_and_unavailable_is_not_green() {
        let html = crate::testing::render(
            HealthBody,
            HealthBodyProps {
                state: PageState::CoreApiDown,
            },
        );
        assert!(html.contains("role=\"alert\""), "{html}");
        let html = crate::testing::render(
            HealthBody,
            HealthBodyProps {
                state: PageState::Unavailable,
            },
        );
        assert!(html.contains("not a clean bill of health"), "{html}");
    }
}
