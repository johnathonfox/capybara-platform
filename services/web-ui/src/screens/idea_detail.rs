//! One trade idea (PLAN B7): the committee's levels and reasoning, core-api's
//! own gate verdict, the data it was judged against, and what each agent run
//! cost.
//!
//! The rationale, key risks and invalidation are MODEL OUTPUT. They render as
//! text nodes only, never as HTML, and are labelled as the committee's words.
use dioxus::prelude::*;

use crate::api::{self, IdeaActionOutcome, IdeaContextView, IdeaDetail as Detail, IdeaRunView};
use crate::app::Route;
use crate::components::NavHeader;
use crate::ideas;

#[component]
pub fn IdeaDetail(id: String) -> Element {
    let fetch_id = id.clone();
    let mut detail = use_resource(move || {
        let id = fetch_id.clone();
        async move { api::idea(id).await }
    });

    rsx! {
        div { class: "min-h-screen bg-slate-50",
            NavHeader {}
            div { class: "mx-auto max-w-4xl p-6",
                Link { to: Route::Ideas {}, class: "text-sm text-slate-500 hover:text-slate-800", "← All ideas" }
                match detail() {
                    None => rsx! { div { class: "mt-4 text-sm text-slate-500", "Loading idea…" } },
                    Some(Err(e)) if e.to_string().contains("no such idea") => rsx! {
                        div { class: "mt-4 rounded-md bg-slate-100 p-4 text-sm text-slate-600", "There is no idea with this id." }
                    },
                    Some(Err(_)) => rsx! {
                        div { class: "mt-4 rounded-md bg-red-50 p-4 text-sm text-red-700", "Could not load this idea. Please try again." }
                    },
                    Some(Ok(d)) => rsx! {
                        Body { detail: d, on_change: move |_| detail.restart() }
                    },
                }
            }
        }
    }
}

#[component]
fn Body(detail: Detail, on_change: EventHandler<()>) -> Element {
    let i = &detail.idea;
    let status = i.effective_status.clone();
    let rr = ideas::recomputed_rr(&i.gate);
    let stated = ideas::stated_rr(&i.idea);
    let verdict = ideas::verdict(&i.gate);
    let violations = ideas::violations(&i.gate);
    let flags = ideas::flags(&i.gate);
    let malformed = ideas::malformed(&i.gate);
    let rationale = ideas::idea_text(&i.idea, "rationale");
    let invalidation = ideas::idea_text(&i.idea, "invalidation");
    let risks = ideas::idea_list(&i.idea, "key_risks");
    let confidence = ideas::idea_text(&i.idea, "confidence");
    let horizon = i
        .idea
        .as_ref()
        .and_then(|v| v.get("horizon_days"))
        .and_then(|v| v.as_i64());
    let reason = i.status_reason.as_deref().map(ideas::reason_label);
    let side = i
        .direction
        .clone()
        .or(i.direction_hint.clone())
        .unwrap_or_else(|| "—".into());
    let can_dismiss = !matches!(
        status.as_str(),
        "rejected" | "failed" | "submitted" | "expired" | "dismissed"
    );
    let total_cost: rust_decimal::Decimal = detail
        .runs
        .iter()
        .filter_map(|r| r.cost_usd.parse::<rust_decimal::Decimal>().ok())
        .sum();

    rsx! {
        div { class: "mt-3 mb-4 flex flex-wrap items-center gap-3",
            h1 { class: "font-mono text-2xl font-semibold text-slate-900", "{i.symbol}" }
            span { class: "rounded px-2 py-0.5 text-xs font-medium {ideas::status_class(&status)}", "{ideas::status_label(&status)}" }
            if let Some(r) = reason.clone() {
                if !matches!(status.as_str(), "analyzed" | "loaded") {
                    span { class: "text-sm text-slate-500", "{r}" }
                }
            }
        }

        div { class: "mb-4 grid grid-cols-2 gap-3 sm:grid-cols-4",
            Fact { label: "Side", value: side }
            Fact { label: "Rating", value: i.rating.clone().or_else(|| ideas::idea_text(&i.idea, "rating")).unwrap_or_else(|| "—".into()) }
            Fact { label: "Entry", value: ideas::level(&i.entry_px, &i.idea, "entry") }
            Fact { label: "Stop", value: ideas::level(&i.stop_px, &i.idea, "stop") }
            Fact { label: "Target", value: ideas::level(&i.target_px, &i.idea, "target") }
            Fact { label: "Price when gathered", value: ideas::money_cell(&i.reference_px) }
            Fact { label: "Risk/reward (rechecked)", value: rr.map(|d| d.to_string()).unwrap_or_else(|| "—".into()) }
            Fact { label: "Risk/reward (model's claim)", value: stated.map(|d| d.to_string()).unwrap_or_else(|| "—".into()) }
            Fact { label: "Confidence", value: confidence.unwrap_or_else(|| "—".into()) }
            Fact { label: "Holding period", value: horizon.map(|h| format!("{h} days")).unwrap_or_else(|| "—".into()) }
            Fact { label: "Expires", value: ideas::expiry_cell(&status, &i.expires_at) }
            Fact { label: "Source", value: if i.origin == "adhoc" { format!("You ({})", i.requested_by.clone().unwrap_or_default()) } else { "Post-close scan".into() } }
        }

        if matches!(status.as_str(), "analyzed" | "loaded") {
            div { class: "mb-4 flex items-center gap-3 rounded-md bg-emerald-50 p-3 text-sm text-emerald-900",
                Link {
                    class: "rounded-md bg-emerald-700 px-3 py-1.5 text-sm font-medium text-white hover:bg-emerald-800",
                    to: crate::app::Route::TradingIdea { id: i.id.clone() },
                    "Load into ticket"
                }
                span { "Fills the order ticket with these levels. You choose the size and submit it yourself." }
            }
        }

        Section { title: "Automatic checks (core-api)",
            match verdict.as_deref() {
                Some("Pass") => rsx! { p { class: "text-sm text-emerald-700", "Passed every check." } },
                Some("Fail") => rsx! { p { class: "text-sm text-red-700", "Failed:" } },
                _ if !malformed.is_empty() => rsx! { p { class: "text-sm text-red-700", "The committee's answer wasn't a valid trade idea:" } },
                _ => rsx! { p { class: "text-sm text-slate-500", "Not checked yet." } },
            }
            if !violations.is_empty() || !malformed.is_empty() {
                ul { class: "mt-1 list-disc pl-5 text-sm text-red-700",
                    for v in violations.iter().chain(malformed.iter()) { li { "{v}" } }
                }
            }
            if !flags.is_empty() {
                p { class: "mt-2 text-xs font-medium text-amber-800", "Worth knowing:" }
                ul { class: "list-disc pl-5 text-sm text-amber-800",
                    for f in flags.iter() { li { "{f}" } }
                }
            }
        }

        if rationale.is_some() || !risks.is_empty() || invalidation.is_some() {
            Section { title: "The committee's reasoning",
                p { class: "mb-2 text-xs text-slate-400", "Written by the AI committee. Checked for its numbers, not for its judgement." }
                if let Some(r) = rationale { p { class: "whitespace-pre-line text-sm text-slate-700", "{r}" } }
                if !risks.is_empty() {
                    p { class: "mt-3 text-xs font-medium text-slate-500", "Key risks" }
                    ul { class: "list-disc pl-5 text-sm text-slate-700", for r in risks.iter() { li { "{r}" } } }
                }
                if let Some(inv) = invalidation {
                    p { class: "mt-3 text-xs font-medium text-slate-500", "Invalidated if" }
                    p { class: "text-sm text-slate-700", "{inv}" }
                }
            }
        }

        if let Some(ctx) = detail.context.clone() {
            ContextSection { ctx }
        }

        RunsSection { runs: detail.runs.clone(), total: total_cost.to_string() }

        if can_dismiss {
            DismissButton { id: i.id.clone(), symbol: i.symbol.clone(), on_change }
        }
    }
}

#[component]
fn Fact(label: String, value: String) -> Element {
    rsx! {
        div { class: "rounded border border-slate-200 bg-white p-2",
            div { class: "text-xs text-slate-500", "{label}" }
            div { class: "font-mono text-sm text-slate-900", "{value}" }
        }
    }
}

#[component]
fn Section(title: String, children: Element) -> Element {
    rsx! {
        div { class: "mb-4 rounded border border-slate-200 bg-white p-4",
            h2 { class: "mb-2 text-sm font-semibold text-slate-700", "{title}" }
            {children}
        }
    }
}

#[component]
fn ContextSection(ctx: IdeaContextView) -> Element {
    let sources: Vec<(String, String)> = ctx
        .source_status
        .as_object()
        .map(|m| {
            m.iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        v.as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| v.to_string()),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let shortable = match ctx.shortable {
        Some(true) => "Yes",
        Some(false) => "No",
        None => "Unknown",
    };
    let earnings = ctx
        .earnings_in_days
        .map(|d| format!("in {d} trading days"))
        .unwrap_or_else(|| "Unknown".into());
    rsx! {
        Section { title: "Data it was judged against",
            div { class: "grid grid-cols-2 gap-2 text-sm sm:grid-cols-4",
                Fact { label: "Session", value: ctx.as_of_session.clone() }
                Fact { label: "Gathered", value: ideas::utc_minute(&ctx.gathered_at) }
                Fact { label: "ATR(14)", value: ideas::money_cell(&ctx.atr14) }
                Fact { label: "Next earnings", value: earnings }
                Fact { label: "Shortable", value: shortable.to_string() }
            }
            if !sources.is_empty() {
                p { class: "mt-3 text-xs font-medium text-slate-500", "Sources" }
                ul { class: "flex flex-wrap gap-2 text-xs",
                    for (name, st) in sources.iter() {
                        li {
                            class: if st == "ok" { "rounded bg-emerald-50 px-2 py-0.5 text-emerald-800" } else { "rounded bg-amber-50 px-2 py-0.5 text-amber-800" },
                            "{name}: {st}"
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn RunsSection(runs: Vec<IdeaRunView>, total: String) -> Element {
    rsx! {
        Section { title: "Agent runs",
            if runs.is_empty() {
                p { class: "text-sm text-slate-500", "No runs yet." }
            } else {
                p { class: "mb-2 text-xs text-slate-500", "Total LLM cost " span { class: "font-mono", "${total}" } }
                table { class: "min-w-full text-left text-sm",
                    thead { class: "text-xs uppercase text-slate-500",
                        tr {
                            th { class: "py-1 pr-4", "Run" }
                            th { class: "py-1 pr-4", "Started" }
                            th { class: "py-1 pr-4", "Outcome" }
                            th { class: "py-1 pr-4", "Cost" }
                            th { class: "py-1", "Note" }
                        }
                    }
                    tbody {
                        for r in runs.iter() {
                            tr { key: "{r.run_id}",
                                td { class: "py-1 pr-4 font-mono", "{r.run_id}" }
                                td { class: "py-1 pr-4 text-xs", "{ideas::utc_minute(&r.started_at)}" }
                                td { class: "py-1 pr-4", "{r.outcome.clone().unwrap_or_else(|| \"running\".into())}" }
                                td { class: "py-1 pr-4 font-mono", "${r.cost_usd}" }
                                td { class: "py-1 text-xs text-slate-500", "{r.error.clone().unwrap_or_default()}" }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn DismissButton(id: String, symbol: String, on_change: EventHandler<()>) -> Element {
    let csrf = crate::csrf::use_csrf_state();
    let mut confirming = use_signal(|| false);
    let mut busy = use_signal(|| false);
    let mut notice = use_signal(|| Option::<String>::None);
    let token = csrf.token().map(str::to_string);
    rsx! {
        div { class: "flex flex-wrap items-center gap-2",
            if confirming() {
                span { class: "text-sm text-slate-700", "Dismiss the {symbol} idea?" }
                button {
                    r#type: "button",
                    disabled: busy() || csrf.is_pending(),
                    class: "rounded bg-slate-800 px-3 py-1 text-sm font-medium text-white disabled:opacity-50",
                    onclick: move |_| {
                        if busy() { return; }
                        busy.set(true);
                        let id = id.clone();
                        let token = token.clone();
                        spawn(async move {
                            match api::dismiss_idea(id, token).await {
                                Ok(IdeaActionOutcome::Ok { .. }) => notice.set(None),
                                Ok(IdeaActionOutcome::Refused { message, .. }) => notice.set(Some(message)),
                                Ok(IdeaActionOutcome::Unreachable) => notice.set(Some(
                                    "Could not reach the server. It MAY have been dismissed; the page has been re-read.".into(),
                                )),
                                Err(e) => notice.set(Some(format!("Failed: {e}"))),
                            }
                            confirming.set(false);
                            busy.set(false);
                            on_change.call(());
                        });
                    },
                    "Yes, dismiss"
                }
                button {
                    r#type: "button",
                    class: "rounded border border-slate-300 px-3 py-1 text-sm text-slate-700",
                    onclick: move |_| confirming.set(false),
                    "Cancel"
                }
            } else {
                button {
                    r#type: "button",
                    class: "rounded border border-slate-300 px-3 py-1 text-sm text-slate-700 hover:bg-slate-50",
                    onclick: move |_| confirming.set(true),
                    "Dismiss"
                }
            }
            if let Some(n) = notice() { span { class: "text-sm text-red-600", "{n}" } }
        }
    }
}
