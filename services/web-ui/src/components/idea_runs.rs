//! **Committee runs** (UI gap #76): every committee run across every idea,
//! newest first, with spend per New York day (the day the daily cap counts)
//! from core-api's `GET /ideas/runs`. Deployment facts: this deployment's
//! runs, not an account-wide figure.
//!
//! A failed read says so; it never reads as an empty log. An open run reads
//! "running", and a failure shows its class, never the raw error text (that
//! stays on the idea's own page).

use contracts::idea_ops::{run_outcome, IdeaRunRow, IdeaRunsPage};
use dioxus::prelude::*;

use crate::app::Route;
use crate::components::idea_status::error_class_label;
use crate::components::ui::{chip_class, format_et, Tone, MICRO_LABEL};
use crate::ideas::agents;

/// The windows the section offers, in New York days (today included).
pub const RUN_WINDOWS: [u32; 3] = [1, 7, 30];

/// A run's outcome chip.
pub fn outcome_chip(row: &IdeaRunRow) -> (Tone, String) {
    match row.outcome.as_deref() {
        None => (Tone::Info, "RUNNING".into()),
        Some(run_outcome::ANALYZED) => (Tone::Good, "ANALYZED".into()),
        Some(run_outcome::REJECTED) => (Tone::Neutral, "REJECTED".into()),
        Some(run_outcome::FAILED) => (Tone::Bad, "FAILED".into()),
        Some(run_outcome::BUDGET) => (Tone::Warn, "OVER RUN CAP".into()),
        Some(run_outcome::LAPSED) => (Tone::Warn, "LAPSED".into()),
        Some(other) => (Tone::Warn, other.to_uppercase()),
    }
}

/// A stored RFC3339 time as New York wall time; the raw text when it does
/// not parse (never a guessed time).
pub fn started_et(ts: &str) -> String {
    match agents::epoch_secs(ts) {
        Some(s) => format_et(s.saturating_mul(1_000_000_000)),
        None => ts.to_string(),
    }
}

pub fn tokens_cell(row: &IdeaRunRow) -> String {
    match (row.tokens_in, row.tokens_out) {
        (Some(i), Some(o)) => format!(
            "{} in · {} out",
            agents::count(i.max(0) as u64),
            agents::count(o.max(0) as u64)
        ),
        _ => "—".into(),
    }
}

/// "newest 100 of the last 7 days" when the page is cut; `None` when whole.
pub fn page_note(page: &IdeaRunsPage) -> Option<String> {
    page.has_more.then(|| {
        format!(
            "Showing the newest {} of {} runs in this window.",
            page.runs.len(),
            page.totals.runs
        )
    })
}

#[component]
pub fn IdeaRuns(
    page: Option<Result<IdeaRunsPage, ServerFnError>>,
    days: u32,
    on_days: EventHandler<u32>,
) -> Element {
    rsx! {
        section { class: "mt-6 rounded-xl border border-slate-200 bg-white p-4", "aria-label": "Committee runs",
            div { class: "mb-3 flex flex-wrap items-baseline justify-between gap-2",
                div {
                    h2 { class: "text-base font-semibold text-slate-900", "Committee runs" }
                    span { class: MICRO_LABEL, "this deployment · every idea" }
                }
                div { class: "flex gap-1", role: "group", "aria-label": "Window",
                    for d in RUN_WINDOWS {
                        button {
                            key: "{d}",
                            r#type: "button",
                            "aria-pressed": if d == days { "true" } else { "false" },
                            class: if d == days {
                                "rounded bg-slate-800 px-2 py-0.5 text-xs font-semibold text-white"
                            } else {
                                "rounded bg-slate-100 px-2 py-0.5 text-xs text-slate-700 hover:bg-slate-200"
                            },
                            onclick: move |_| on_days.call(d),
                            if d == 1 { "Today" } else { "{d} days" }
                        }
                    }
                }
            }
            match page {
                None => rsx! { div { class: "text-sm text-slate-500", "Loading committee runs…" } },
                Some(Err(_)) => rsx! {
                    div { class: "rounded-md bg-red-50 p-3 text-sm text-red-700",
                        "Could not load committee runs. This is an error reading them, not an empty log."
                    }
                },
                Some(Ok(p)) => rsx! { RunsBody { page: p } },
            }
        }
    }
}

#[component]
fn RunsBody(page: IdeaRunsPage) -> Element {
    let t = &page.totals;
    let mut outcomes: Vec<(String, i64)> =
        t.by_outcome.iter().map(|(k, v)| (k.clone(), *v)).collect();
    outcomes.sort_by_key(|o| std::cmp::Reverse(o.1));
    let note = page_note(&page);
    if page.runs.is_empty() {
        return rsx! {
            div { class: "rounded-md bg-slate-100 p-3 text-sm text-slate-600",
                "No committee runs in this window."
            }
        };
    }
    rsx! {
        div { class: "mb-3 flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-slate-600",
            span { "{t.runs} run(s) · " span { class: "font-mono text-slate-800", "${t.cost_usd}" } " LLM spend" }
            if t.open > 0 {
                span { class: chip_class(Tone::Info), "{t.open} RUNNING" }
            }
            for (o, n) in outcomes {
                span { key: "{o}", class: "text-slate-500", "{n} {o}" }
            }
        }
        if page.by_day.len() > 1 {
            div { class: "mb-3 flex flex-wrap gap-2 text-xs",
                for d in page.by_day.iter() {
                    span { key: "{d.day_et}", class: "rounded bg-slate-100 px-2 py-0.5 text-slate-700",
                        "{d.day_et} · {d.runs} · ${d.cost_usd}"
                    }
                }
            }
        }
        div { class: "overflow-x-auto",
            table { class: "min-w-full divide-y divide-slate-200 text-left text-sm",
                thead { class: "bg-slate-100 text-xs font-semibold uppercase text-slate-500",
                    tr {
                        th { class: "px-3 py-2", "Started" }
                        th { class: "px-3 py-2", "Symbol" }
                        th { class: "px-3 py-2", "Source" }
                        th { class: "px-3 py-2", "Outcome" }
                        th { class: "px-3 py-2 text-right", "Cost" }
                        th { class: "px-3 py-2", "Tokens" }
                        th { class: "px-3 py-2", "Models" }
                        th { class: "px-3 py-2", "Took" }
                    }
                }
                tbody { class: "divide-y divide-slate-100",
                    for r in page.runs.iter() {
                        RunRow { key: "{r.run_id}", row: r.clone() }
                    }
                }
            }
        }
        if let Some(n) = note {
            p { class: "mt-2 text-xs text-slate-500", "{n}" }
        }
    }
}

#[component]
fn RunRow(row: IdeaRunRow) -> Element {
    let (tone, label) = outcome_chip(&row);
    let why = row.error_class.as_deref().map(error_class_label);
    let took =
        agents::run_duration(&row.started_at, &row.finished_at).unwrap_or_else(|| "—".into());
    let source = match row.origin.as_deref() {
        Some("scan") => "Daily scan",
        Some("adhoc") => "Analyze symbol",
        _ => "—",
    };
    rsx! {
        tr {
            td { class: "whitespace-nowrap px-3 py-2 font-mono text-xs text-slate-600", "{started_et(&row.started_at)}" }
            td { class: "px-3 py-2",
                Link { to: Route::IdeaDetail { id: row.idea_id.clone() }, class: "font-semibold text-brand-strong underline",
                    "{row.symbol}"
                }
            }
            td { class: "px-3 py-2 text-xs text-slate-600", "{source}" }
            td { class: "px-3 py-2",
                span { class: chip_class(tone), "{label}" }
                if let Some(w) = why {
                    div { class: "mt-0.5 text-xs text-slate-500", "{w}" }
                }
            }
            td { class: "px-3 py-2 text-right font-mono text-xs", "${row.cost_usd}" }
            td { class: "px-3 py-2 font-mono text-xs text-slate-600", "{tokens_cell(&row)}" }
            td { class: "px-3 py-2 text-xs text-slate-600", "{row.models.join(\", \")}" }
            td { class: "px-3 py-2 font-mono text-xs text-slate-600", "{took}" }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::idea_ops::IdeaRunTotals;

    fn row(outcome: Option<&str>, class: Option<&str>) -> IdeaRunRow {
        IdeaRunRow {
            run_id: 1,
            idea_id: "idea_0123456789abcdef0123456789abcdef".into(),
            symbol: "AAPL".into(),
            origin: Some("scan".into()),
            started_at: "2026-10-09T12:31:00.5+00:00".into(),
            finished_at: outcome.map(|_| "2026-10-09T12:33:30Z".into()),
            outcome: outcome.map(Into::into),
            error_class: class.map(Into::into),
            cost_usd: "0.42".into(),
            tokens_in: Some(1200),
            tokens_out: Some(400),
            models: vec!["claude-haiku-5-5".into()],
        }
    }

    fn page(runs: Vec<IdeaRunRow>, has_more: bool) -> IdeaRunsPage {
        IdeaRunsPage {
            since: "2026-10-03T04:00:00+00:00".into(),
            limit: 100,
            has_more,
            totals: IdeaRunTotals {
                runs: 120,
                cost_usd: "3.1".into(),
                ..Default::default()
            },
            runs,
            by_day: vec![],
        }
    }

    #[test]
    fn outcomes_read_as_words_and_an_open_run_is_running() {
        assert_eq!(outcome_chip(&row(None, None)).1, "RUNNING");
        assert_eq!(outcome_chip(&row(Some("analyzed"), None)).0, Tone::Good);
        assert_eq!(
            outcome_chip(&row(Some("failed"), Some("throttled"))).0,
            Tone::Bad
        );
        assert_eq!(
            outcome_chip(&row(Some("lapsed"), Some("lease_lapsed"))).1,
            "LAPSED"
        );
        assert_eq!(
            started_et("2026-10-09T12:31:00.5+00:00"),
            "Oct 9 08:31:00 ET"
        );
        assert_eq!(started_et("garbage"), "garbage");
        assert_eq!(tokens_cell(&row(None, None)), "1,200 in · 400 out");
    }

    #[test]
    fn a_cut_page_says_so_and_a_whole_one_does_not() {
        assert!(page_note(&page(vec![row(None, None)], true))
            .unwrap()
            .contains("newest 1 of 120"));
        assert_eq!(page_note(&page(vec![row(None, None)], false)), None);
    }

    #[derive(Props, Clone, PartialEq)]
    struct Host {
        page: Option<Result<IdeaRunsPage, ServerFnError>>,
    }

    fn host(p: Host) -> Element {
        rsx! { IdeaRuns { page: p.page, days: 7, on_days: move |_| {} } }
    }

    #[test]
    fn a_failed_read_is_not_an_empty_log() {
        let html = crate::testing::render(
            host,
            Host {
                page: Some(Err(ServerFnError::new("x"))),
            },
        );
        assert!(html.contains("not an empty log"), "{html}");
        assert!(!html.contains("No committee runs"), "{html}");
        let empty = crate::testing::render(
            host,
            Host {
                page: Some(Ok(page(vec![], false))),
            },
        );
        assert!(
            empty.contains("No committee runs in this window."),
            "{empty}"
        );
    }
}
