//! One trade idea (PLAN B7): the committee's levels and reasoning, core-api's
//! own gate verdict, the data it was judged against, and what each agent run
//! cost.
//!
//! The rationale, key risks and invalidation are MODEL OUTPUT. They render as
//! text nodes only, never as HTML, and are labelled as the committee's words.
use dioxus::prelude::*;

use crate::api::{self, IdeaActionOutcome, IdeaContextView, IdeaDetail as Detail, IdeaRunView};
use crate::app::Route;
use crate::ideas;

#[component]
pub fn IdeaDetail(id: String) -> Element {
    let fetch_id = id.clone();
    let mut detail = use_resource(move || {
        let id = fetch_id.clone();
        async move { api::idea(id).await }
    });

    rsx! {
        div { class: "min-w-0",
            div { class: "mx-auto max-w-6xl p-6",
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
                    class: "inline-flex min-h-9 items-center rounded-lg bg-brand px-3 text-sm font-semibold text-on-brand hover:opacity-90 disabled:opacity-50",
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

/// One committee turn, for display.
#[derive(Clone, Debug, PartialEq)]
pub struct TurnView {
    pub role: String,
    pub tier: String,
    pub output: String,
}

/// The committee transcript as turns. Tolerant: an unexpected shape yields
/// nothing rather than an error, and the raw JSON stays available.
pub fn transcript_turns(t: Option<&serde_json::Value>) -> Vec<TurnView> {
    t.and_then(|v| v.as_array())
        .map(|turns| {
            turns
                .iter()
                .filter_map(|turn| {
                    Some(TurnView {
                        role: turn.get("role")?.as_str()?.to_string(),
                        tier: turn
                            .get("tier")
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .to_string(),
                        output: turn.get("output")?.as_str()?.to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The models a run used, in one line: `{"analyst": "claude-…"}` becomes
/// `analyst claude-…`, a list becomes a comma list.
pub fn models_line(m: Option<&serde_json::Value>) -> Option<String> {
    let v = m?;
    let line = match v {
        serde_json::Value::Object(map) => map
            .iter()
            .map(|(k, v)| {
                format!(
                    "{k} {}",
                    v.as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| v.to_string())
                )
            })
            .collect::<Vec<_>>()
            .join(" · "),
        serde_json::Value::Array(items) => items
            .iter()
            .map(|x| {
                x.as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| x.to_string())
            })
            .collect::<Vec<_>>()
            .join(", "),
        serde_json::Value::String(s) => s.clone(),
        _ => return None,
    };
    (!line.is_empty()).then_some(line)
}

#[component]
fn RunsSection(runs: Vec<IdeaRunView>, total: String) -> Element {
    rsx! {
        Section { title: "Agent runs",
            if runs.is_empty() {
                p { class: "text-sm text-slate-500", "No runs yet." }
            } else {
                p { class: "mb-2 text-xs text-slate-500", "Total LLM cost " span { class: "font-mono", "${total}" } }
                div { class: "flex flex-col divide-y divide-slate-200",
                    for r in runs.iter() {
                        {
                            let turns = transcript_turns(r.transcript.as_ref());
                            let models = models_line(r.models.as_ref());
                            let tokens = match (r.tokens_in, r.tokens_out) {
                                (Some(i), Some(o)) => Some(format!("{i} in / {o} out")),
                                _ => None,
                            };
                            rsx! {
                                div { key: "{r.run_id}", class: "py-2",
                                    div { class: "flex flex-wrap items-baseline gap-x-4 gap-y-1 text-sm",
                                        span { class: "font-mono text-slate-500", "#{r.run_id}" }
                                        span { class: "text-xs text-slate-500", "{ideas::utc_minute(&r.started_at)}" }
                                        span { class: "font-medium text-slate-800", "{r.outcome.clone().unwrap_or_else(|| \"running\".into())}" }
                                        span { class: "font-mono", "${r.cost_usd}" }
                                        if let Some(t) = tokens {
                                            span { class: "font-mono text-xs text-slate-500", "{t}" }
                                        }
                                    }
                                    if let Some(m) = models {
                                        p { class: "mt-0.5 text-xs text-slate-500", "Models: {m}" }
                                    }
                                    if let Some(e) = r.error.clone().filter(|e| !e.is_empty()) {
                                        p { class: "mt-0.5 text-xs text-red-700", "{e}" }
                                    }
                                    if !turns.is_empty() {
                                        details { class: "mt-1",
                                            summary { class: "cursor-pointer text-xs font-medium text-brand-strong",
                                                "Committee transcript ({turns.len()} turns)"
                                            }
                                            ol { class: "mt-2 flex flex-col gap-2",
                                                for (i , t) in turns.iter().enumerate() {
                                                    li { key: "{i}", class: "rounded-lg bg-slate-50 p-2",
                                                        p { class: "mb-1 font-mono text-[11px] uppercase tracking-wide text-slate-500",
                                                            "{t.role}"
                                                            if !t.tier.is_empty() { " · {t.tier}" }
                                                        }
                                                        // Model output: a text node, never markup.
                                                        p { class: "whitespace-pre-wrap text-[13px] text-slate-800", "{t.output}" }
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
                    class: "inline-flex min-h-9 items-center rounded-lg bg-brand px-3 text-sm font-semibold text-on-brand hover:opacity-90 disabled:opacity-50",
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

#[cfg(test)]
mod transcript_tests {
    use super::*;

    #[test]
    fn transcripts_and_models_are_read_tolerantly() {
        let t = serde_json::json!([{"role": "analyst", "tier": "strong", "output": "Long."}, {"bad": 1}]);
        let turns = transcript_turns(Some(&t));
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].role, "analyst");
        assert!(transcript_turns(Some(&serde_json::json!("x"))).is_empty());
        assert!(transcript_turns(None).is_empty());
        let m = serde_json::json!({"analyst": "m1", "critic": "m2"});
        assert_eq!(
            models_line(Some(&m)).as_deref(),
            Some("analyst m1 · critic m2")
        );
        assert_eq!(
            models_line(Some(&serde_json::json!(["a", "b"]))).as_deref(),
            Some("a, b")
        );
        assert_eq!(models_line(None), None);
    }
}
