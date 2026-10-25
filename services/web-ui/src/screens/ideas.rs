//! The Ideas screen (PLAN B7, DECISIONS 21): trade ideas from the daily scan
//! and from "Analyze symbol", split into tabs, with today's LLM budget, the
//! pipeline's own status (the committee worker and the scanner, UI gaps
//! #74/#75) and every committee run (gap #76).
//!
//! The scan time is never assumed: it is the scanner's own report, and when
//! that cannot be read no time is shown at all (gap #77). An admin can pause
//! the daily scan here (DECISIONS 26); paused, no hint promises a scan.
//!
//! Nothing here can place an order. "Analyze" queues work for the agents and
//! "Dismiss" (on the detail screen) closes an idea; loading an idea into the
//! order ticket comes with PLAN B9, and even then the operator's own submit
//! is what sends anything.
//!
//! As on the scanner, "loading", "could not load" and "nothing here" are
//! three different states and must not look alike.
use dioxus::prelude::*;

use crate::api::{self, IdeaBudget, IdeaView, LatestScan};
use crate::app::Route;
use crate::components::idea_runs::IdeaRuns;
use crate::components::idea_status::{self, PipelineStrip};
use crate::components::scan_pause::{self, ScanPauseControl};
use crate::ideas::{self, AnalyzeNext, Tab, TABS};

/// Re-fetch cadence. Analyses take minutes; 20s is fresh enough to watch one
/// finish without hammering core-api.
#[cfg_attr(not(feature = "web"), allow(dead_code))]
const REFRESH_MS: u32 = 20_000;

fn use_refresh_tick() -> Signal<u32> {
    #[allow(unused_mut)]
    let mut tick = use_signal(|| 0u32);
    #[cfg(feature = "web")]
    use_future(move || async move {
        loop {
            gloo_timers::future::TimeoutFuture::new(REFRESH_MS).await;
            tick.set(tick() + 1);
        }
    });
    tick
}

#[component]
pub fn Ideas() -> Element {
    // `use_resource`, never `use_server_future`: a third suspense point under
    // `RequireAuth` + `NavHeader` hits the Dioxus 0.7.9 hydration bug
    // documented on `crate::auth::RequireAuth`.
    let tick = use_refresh_tick();
    let mut list = use_resource(move || async move {
        let _ = tick();
        api::ideas().await
    });
    let mut budget = use_resource(move || async move {
        let _ = tick();
        api::idea_budget().await
    });
    let scan = use_resource(move || async move {
        let _ = tick();
        api::idea_latest_scan().await
    });
    let worker = use_resource(move || async move {
        let _ = tick();
        api::idea_worker().await
    });
    let mut scout = use_resource(move || async move {
        let _ = tick();
        api::idea_scout().await
    });
    // core-api's daily scan setting (DECISIONS 26): who paused it and when.
    let mut setting = use_resource(move || async move {
        let _ = tick();
        api::idea_scan_setting().await
    });
    // The ROLE decides who may pause, as on activation (R-BL7). Three
    // answers: a role still loading or unreadable is not "not an admin".
    let user = use_resource(api::current_user);
    let role: Option<Result<Option<String>, ()>> =
        user().map(|r| r.map(|u| u.map(|u| u.role)).map_err(|_| ()));
    let mut run_days = use_signal(|| 7u32);
    // Tagged with the window it answers, so a new window reads "loading"
    // instead of showing the old window's totals under the new button.
    let runs = use_resource(move || async move {
        let _ = tick();
        let days = run_days();
        (days, api::idea_runs(days).await)
    });
    let mut tab = use_signal(|| Tab::Actionable);
    let scan_paused = setting()
        .and_then(|r| r.ok())
        .map(|v| scan_pause::is_paused(&v));
    // The empty-state hint names the scan time only when the scanner said it,
    // and promises no scan while the daily scan is paused.
    let scan_hint = match scout() {
        Some(Ok(r)) => idea_status::scan_hint(&r, scan_paused),
        _ => None,
    };

    rsx! {
        div { class: "min-w-0",
            div { class: "mx-auto max-w-6xl p-6",
                h1 { class: "mb-1 text-2xl font-bold tracking-tight text-slate-900", "Trade ideas" }
                p { class: "mb-4 text-sm text-slate-500",
                    "Ideas from the agent committee. Every number shown was rechecked by core-api, and nothing here places an order: you load an idea into the ticket, size it, and submit it yourself."
                }

                BudgetLine { budget: budget() }
                PipelineStrip { worker: worker(), scout: scout(), scan_paused }
                if scan_pause::offers_control(scout().as_ref()) {
                    ScanPauseControl {
                        setting: setting(),
                        role,
                        on_changed: move |_| {
                            setting.restart();
                            scout.restart();
                        },
                    }
                }
                match scan() {
                    Some(Ok(latest)) => rsx! { ScanLine { latest, on_pick: move |t| tab.set(t) } },
                    Some(Err(_)) => rsx! {
                        div { class: "mb-4 rounded-md bg-red-50 p-3 text-sm text-red-700",
                            "The latest scan could not be read. This is an error reading it, not a scan that never ran."
                        }
                    },
                    None => rsx! {},
                }
                AnalyzeForm {
                    on_queued: move |_| {
                        list.restart();
                        budget.restart();
                    },
                }

                div { class: "mb-3 flex gap-1 border-b border-slate-200", role: "tablist", "aria-label": "Idea status",
                    for t in TABS {
                        button {
                            key: "{t.label()}",
                            r#type: "button",
                            role: "tab",
                            "aria-selected": if tab() == t { "true" } else { "false" },
                            class: if tab() == t {
                                "border-b-2 border-brand px-3 py-2 text-sm font-semibold text-slate-900"
                            } else {
                                "border-b-2 border-transparent px-3 py-2 text-sm text-slate-500 hover:text-slate-800"
                            },
                            onclick: move |_| tab.set(t),
                            "{t.label()}"
                        }
                    }
                }

                match list() {
                    None => rsx! {
                        div { class: "text-sm text-slate-500", "Loading ideas…" }
                    },
                    Some(Err(_)) => rsx! {
                        div { class: "rounded-md bg-red-50 p-4 text-sm text-red-700",
                            "Could not load ideas. This is an error reading them, not an empty list."
                        }
                    },
                    Some(Ok(resp)) => {
                        let shown: Vec<IdeaView> = resp
                            .ideas
                            .into_iter()
                            .filter(|i| tab().contains(&i.effective_status))
                            .collect();
                        rsx! { IdeaTable { ideas: shown, tab: tab(), scan_hint: scan_hint.clone() } }
                    }
                }

                IdeaRuns {
                    page: runs().filter(|(d, _)| *d == run_days()).map(|(_, p)| p),
                    days: run_days(),
                    on_days: move |d| run_days.set(d),
                }
            }
        }
    }
}

/// What the latest recorded scan did, so a morning where the committee
/// rejected everything doesn't look like a scan that never ran. Each count
/// switches to its tab. Only successful scans are recorded: a failed one is
/// the scanner's to report (the pipeline strip above).
#[component]
fn ScanLine(latest: LatestScan, on_pick: EventHandler<Tab>) -> Element {
    let Some(s) = latest.scan else {
        return rsx! {
            div { class: "mb-4 rounded-md border border-slate-200 bg-white p-3 text-sm text-slate-500",
                "No daily scan has been recorded yet."
            }
        };
    };
    let funnel = ideas::scan_funnel(s.universe, s.ranked, s.inserted);
    let counts = ideas::scan_tab_counts(&s.ideas);
    let (drops, markers) = idea_status::split_dropped(&s.dropped);
    let ran = s
        .finished_at
        .as_deref()
        .map(ideas::utc_minute)
        .unwrap_or_else(|| "still running".to_string());
    rsx! {
        div { class: "mb-4 rounded-md border border-slate-200 bg-white p-3 text-sm text-slate-700",
            div { class: "flex flex-wrap items-baseline gap-x-2",
                span { class: "font-medium", "Latest recorded scan" }
                span { class: "text-xs text-slate-500", "session {s.session_date} · ran {ran}" }
            }
            div { class: "mt-1 flex flex-wrap items-center gap-x-3 gap-y-1",
                span { "{funnel}" }
                for (t, n) in counts.iter().copied() {
                    button {
                        key: "{t.label()}",
                        r#type: "button",
                        class: "rounded bg-slate-100 px-2 py-0.5 text-xs text-slate-700 hover:bg-slate-200",
                        onclick: move |_| on_pick.call(t),
                        "{n} {t.label().to_lowercase()}"
                    }
                }
            }
            if !drops.is_empty() {
                div { class: "mt-1 text-xs text-slate-500",
                    "Dropped: "
                    {drops.iter().map(|(k, n)| format!("{n} {}", idea_status::drop_label(k))).collect::<Vec<_>>().join(" · ")}
                }
            }
            for m in markers {
                div { key: "{m}", class: "mt-1 flex items-center gap-2 text-xs",
                    span { class: crate::components::ui::chip_class(crate::components::ui::Tone::Warn), "DEGRADED" }
                    span { class: "text-amber-900", "{idea_status::degraded_label(&m)}" }
                }
            }
        }
    }
}

#[component]
fn BudgetLine(budget: Option<Result<IdeaBudget, ServerFnError>>) -> Element {
    match budget {
        Some(Ok(b)) => rsx! {
            div { class: "mb-4 flex flex-wrap gap-4 text-xs text-slate-500",
                span { "LLM spend today "
                    span { class: "font-mono text-slate-700", "${b.spent_usd}" }
                    " of "
                    span { class: "font-mono", "${b.cap_usd}" }
                }
                span { "Remaining " span { class: "font-mono text-slate-700", "${b.remaining_usd}" } }
                span { "Analyses requested today {b.adhoc_today} of {b.adhoc_max}" }
            }
        },
        // Unknown is said as unknown, never as $0 spent.
        Some(Err(_)) => rsx! {
            div { class: "mb-4 text-xs text-red-600", "Today's LLM spend is unavailable." }
        },
        None => rsx! { div { class: "mb-4 h-4" } },
    }
}

#[component]
fn AnalyzeForm(on_queued: EventHandler<()>) -> Element {
    let csrf = crate::csrf::use_csrf_state();
    let mut symbol = use_signal(String::new);
    let mut allow_held = use_signal(|| false);
    let mut busy = use_signal(|| false);
    let mut notice = use_signal(|| Option::<(bool, String)>::None);
    let navigator = use_navigator();

    let normalized = ideas::normalize_symbol(&symbol());
    let token = csrf.token().map(str::to_string);
    let can_submit = normalized.is_some() && !busy() && !csrf.is_pending();

    rsx! {
        form {
            class: "mb-5 flex flex-wrap items-end gap-3 rounded-xl border border-slate-200 bg-white p-4",
            onsubmit: move |e| {
                e.prevent_default();
                let Some(sym) = ideas::normalize_symbol(&symbol()) else { return };
                if busy() { return; }
                busy.set(true);
                notice.set(None);
                let token = token.clone();
                let held = allow_held();
                spawn(async move {
                    let outcome = api::analyze_idea(sym.clone(), held, token)
                        .await
                        .map_err(|e| e.to_string());
                    match ideas::after_analyze(&sym, outcome) {
                        AnalyzeNext::Open(id) => {
                            symbol.set(String::new());
                            allow_held.set(false);
                            on_queued.call(());
                            navigator.push(Route::IdeaDetail { id });
                        }
                        // Only an accepted request reads as good news.
                        AnalyzeNext::Notice(true, text) => {
                            symbol.set(String::new());
                            allow_held.set(false);
                            on_queued.call(());
                            notice.set(Some((true, text)));
                        }
                        AnalyzeNext::Notice(false, text) => notice.set(Some((false, text))),
                        AnalyzeNext::Held => notice.set(Some((
                            false,
                            format!("You already hold {sym}. Tick \"Even if I already hold it\" to analyze it anyway."),
                        ))),
                    }
                    busy.set(false);
                });
            },
            label { class: "flex flex-col text-xs font-medium text-slate-500",
                "Analyze a symbol"
                input {
                    r#type: "text",
                    placeholder: "NVDA",
                    class: "mt-1 w-32 rounded border border-slate-300 px-2 py-1 text-sm uppercase text-slate-800",
                    value: "{symbol}",
                    oninput: move |e| symbol.set(e.value()),
                }
            }
            label { class: "flex items-center gap-1 text-xs text-slate-600",
                input {
                    r#type: "checkbox",
                    checked: allow_held(),
                    onchange: move |e| allow_held.set(e.checked()),
                }
                "Even if I already hold it"
            }
            button {
                r#type: "submit",
                disabled: !can_submit,
                class: "inline-flex min-h-9 items-center rounded-lg bg-brand px-3 text-sm font-semibold text-on-brand hover:opacity-90 disabled:opacity-50",
                if busy() { "Queuing…" } else { "Analyze" }
            }
            if !symbol().trim().is_empty() && normalized.is_none() {
                span { class: "text-xs text-red-600", "Not a US stock or ETF symbol." }
            }
            if let Some((good, text)) = notice() {
                span { class: if good { "text-xs text-slate-600" } else { "text-xs text-red-600" }, "{text}" }
            }
        }
    }
}

#[component]
fn IdeaTable(ideas: Vec<IdeaView>, tab: Tab, scan_hint: Option<String>) -> Element {
    if ideas.is_empty() {
        let empty = match tab {
            Tab::Actionable => match &scan_hint {
                Some(s) => format!(
                    "No ideas are ready right now. {s}. You can also analyze a symbol above."
                ),
                None => "No ideas are ready right now. You can analyze a symbol above.".to_string(),
            },
            Tab::InProgress => "Nothing is being worked on.".to_string(),
            Tab::Rejected => "No rejected ideas.".to_string(),
            Tab::Closed => "No closed ideas.".to_string(),
        };
        return rsx! {
            div { class: "rounded-md bg-slate-100 p-4 text-sm text-slate-600", "{empty}" }
        };
    }
    rsx! {
        div { class: "overflow-x-auto rounded-xl border border-slate-200 bg-white",
            table { class: "min-w-full divide-y divide-slate-200 text-left text-sm",
                thead { class: "bg-slate-100 text-xs font-semibold uppercase text-slate-500",
                    tr {
                        th { class: "px-4 py-2", "Symbol" }
                        th { class: "px-4 py-2", "Status" }
                        th { class: "px-4 py-2", "Side" }
                        th { class: "px-4 py-2", "Entry" }
                        th { class: "px-4 py-2", "Stop" }
                        th { class: "px-4 py-2", "Target" }
                        th { class: "px-4 py-2", "Risk/reward" }
                        th { class: "px-4 py-2", "Source" }
                        th { class: "px-4 py-2", "Expires" }
                    }
                }
                tbody { class: "divide-y divide-slate-100",
                    for i in ideas.iter() {
                        IdeaRow { key: "{i.id}", idea: i.clone() }
                    }
                }
            }
        }
    }
}

#[component]
fn IdeaRow(idea: IdeaView) -> Element {
    let rr = ideas::recomputed_rr(&idea.gate);
    let stated = ideas::stated_rr(&idea.idea);
    let entry = ideas::level(&idea.entry_px, &idea.idea, "entry");
    let stop = ideas::level(&idea.stop_px, &idea.idea, "stop");
    let target = ideas::level(&idea.target_px, &idea.idea, "target");
    // Flag a claim that disagrees with the levels by more than rounding.
    let mismatch = matches!((rr, stated), (Some(r), Some(s)) if (r - s.round_dp(2)).abs() > rust_decimal::Decimal::new(5, 2));
    let rr_text = rr.map(|d| d.to_string()).unwrap_or_else(|| "—".into());
    let side = idea
        .direction
        .clone()
        .or(idea.direction_hint.clone())
        .unwrap_or_else(|| "—".into());
    let source = if idea.origin == "adhoc" {
        "You"
    } else {
        "Scan"
    };
    let status = idea.effective_status.clone();
    let reason = idea.status_reason.as_deref().map(ideas::reason_label);
    rsx! {
        tr {
            td { class: "px-4 py-2 font-mono font-semibold",
                Link { to: Route::IdeaDetail { id: idea.id.clone() }, class: "text-slate-900 hover:underline", "{idea.symbol}" }
            }
            td { class: "px-4 py-2",
                span { class: "rounded px-2 py-0.5 text-xs font-medium {ideas::status_class(&status)}", "{ideas::status_label(&status)}" }
                if let Some(r) = reason {
                    if !matches!(status.as_str(), "analyzed" | "loaded") {
                        div { class: "mt-1 text-xs text-slate-500", "{r}" }
                    }
                }
            }
            td { class: "px-4 py-2 capitalize", "{side}" }
            td { class: "px-4 py-2 font-mono", "{entry}" }
            td { class: "px-4 py-2 font-mono", "{stop}" }
            td { class: "px-4 py-2 font-mono", "{target}" }
            td { class: "px-4 py-2 font-mono",
                "{rr_text}"
                if mismatch {
                    span {
                        class: "ml-1 rounded bg-red-100 px-1 text-xs text-red-700",
                        title: "The model claimed a different risk/reward than its own levels give.",
                        "≠ claim"
                    }
                }
            }
            td { class: "px-4 py-2 text-xs text-slate-500", "{source}" }
            td { class: "px-4 py-2 text-xs text-slate-500", "{ideas::expiry_cell(&status, &idea.expires_at)}" }
        }
    }
}

#[cfg(test)]
mod scan_line_tests {
    use super::*;
    use crate::api::ScanSummary;
    use crate::testing::render;

    #[derive(Props, Clone, PartialEq)]
    struct Host {
        latest: LatestScan,
    }

    fn host(p: Host) -> Element {
        rsx! { ScanLine { latest: p.latest, on_pick: move |_| {} } }
    }

    #[test]
    fn a_scan_that_rejected_everything_says_so() {
        let mut ideas = std::collections::BTreeMap::new();
        ideas.insert("rejected".to_string(), 5);
        let html = render(
            host,
            Host {
                latest: LatestScan {
                    scan: Some(ScanSummary {
                        session_date: "2026-10-02".into(),
                        started_at: "2026-10-05T12:30:40Z".into(),
                        finished_at: Some("2026-10-05T12:30:44.795Z".into()),
                        universe: Some(12_601),
                        ranked: Some(36),
                        inserted: 5,
                        ideas,
                        dropped: serde_json::json!({
                            "below_shortlist": 40, "held": 2,
                            "earnings_calendar_unavailable": 1
                        }),
                    }),
                },
            },
        );
        assert!(html.contains("Latest recorded scan"));
        assert!(
            html.contains("Dropped: 40 below the shortlist · 2 already held"),
            "{html}"
        );
        assert!(
            html.contains("DEGRADED") && html.contains("earnings blackout was not applied"),
            "{html}"
        );
        assert!(html.contains("session 2026-10-02 · ran 2026-10-05 12:30 UTC"));
        assert!(html.contains("12,601 symbols → 36 ranked → 5 ideas"));
        assert!(html.contains("5 rejected"));
    }

    #[test]
    fn a_summary_without_dropped_still_decodes() {
        let v: ScanSummary = serde_json::from_value(serde_json::json!({
            "session_date": "2026-10-02", "started_at": "2026-10-05T12:30:40Z", "inserted": 0
        }))
        .unwrap();
        assert!(v.dropped.is_null());
    }

    #[test]
    fn the_empty_hint_names_the_scan_time_only_when_the_scanner_said_it() {
        #[derive(Props, Clone, PartialEq)]
        struct T {
            hint: Option<String>,
        }
        fn t(p: T) -> Element {
            rsx! { IdeaTable { ideas: vec![], tab: Tab::Actionable, scan_hint: p.hint } }
        }
        let known = render(
            t,
            T {
                hint: Some(
                    "Daily scan · weekdays 08:30 ET · premarket, scans the previous session".into(),
                ),
            },
        );
        assert!(known.contains("weekdays 08:30 ET"), "{known}");
        let unknown = render(t, T { hint: None });
        assert!(
            !unknown.contains("after the US close") && !unknown.contains("ET"),
            "{unknown}"
        );
    }

    #[test]
    fn no_scan_yet_is_said_plainly() {
        let html = render(
            host,
            Host {
                latest: LatestScan { scan: None },
            },
        );
        assert!(html.contains("No daily scan has been recorded yet."));
    }
}
