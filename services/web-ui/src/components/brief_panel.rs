//! **New strategy** on `/factory` (DECISIONS 22): an admin writes a brief,
//! agent-runner's brief worker authors a spec for it, and core-api's
//! promotion gate judges it. The list shows core-api's own verdict for each
//! brief's version, never the worker's claim.
//!
//! Nothing here runs a strategy: an approved version waits for an admin to
//! activate it on its own page, exactly as before. What a brief does spend
//! is real LLM money, up to the per-run cap, under a daily ceiling core-api
//! enforces; the budget line says how much.
//!
//! `use_resource`, never `use_server_future` (the hydration bug documented
//! on `crate::auth::RequireAuth`). Loading, failed and empty are separate
//! states and never look alike.

use contracts::brief_ops::{BriefBudget, BriefRunView, BriefView, BriefWorkerReport};
use dioxus::prelude::*;

use crate::api::{self, BriefActionOutcome};
use crate::components::ui::{chip_class, use_tick, Tone, BTN_PRIMARY, BTN_ROW, CARD, MICRO_LABEL};
use crate::factory::briefs;
use crate::screens::factory::strategy_detail_href;

/// Briefs take minutes; 15s is fresh enough to watch one move.
const REFRESH_MS: u32 = 15_000;
/// Objective limits when core-api's budget could not be read.
const OBJECTIVE_MIN: i64 = 10;
const OBJECTIVE_MAX: i64 = 1000;

#[component]
pub fn BriefPanel() -> Element {
    let tick = use_tick(REFRESH_MS);
    let mut list = use_resource(move || async move {
        let _ = tick();
        api::briefs().await
    });
    let mut budget = use_resource(move || async move {
        let _ = tick();
        api::brief_budget().await
    });
    let worker = use_resource(move || async move {
        let _ = tick();
        api::brief_worker().await.map_err(|e| e.to_string())
    });
    // The ROLE decides who may ask, as on activation (R-BL7). Hiding the form
    // is a convenience: core-api refuses a non-admin either way.
    let user = use_resource(api::current_user);
    let role = user().and_then(|r| r.ok()).flatten().map(|u| u.role);
    let admin = crate::screens::strategy_detail::may_change_activation(role.as_deref());
    let worker_now = worker();

    rsx! {
        section { class: "mb-6 {CARD} p-4", "aria-label": "New strategy",
            div { class: "mb-1 flex flex-wrap items-baseline justify-between gap-2",
                h2 { class: "text-lg font-semibold text-slate-900", "New strategy" }
                WorkerLine { report: worker_now.clone() }
            }
            p { class: "mb-3 text-sm text-slate-500",
                "Describe what you want. The agents write a strategy spec, and core-api's promotion gate backtests it and approves or rejects it. An approved strategy is not running: an admin activates it on its page. Each run spends real LLM money, up to its per-run cap."
            }
            BudgetLine { budget: budget() }
            if admin {
                NewBriefForm {
                    budget: budget().and_then(|b| b.ok()),
                    worker_ok: briefs::worker_accepts(worker_now.as_ref()),
                    on_queued: move |_| {
                        list.restart();
                        budget.restart();
                    },
                }
            } else {
                p { class: "mb-3 text-sm text-slate-500", "Creating strategies is admin-only." }
            }
            match list() {
                None => rsx! { div { class: "text-sm text-slate-400", "Loading briefs…" } },
                Some(Err(_)) => rsx! {
                    div { class: "rounded-md bg-red-50 p-3 text-sm text-red-700", role: "status",
                        "Could not load briefs. This is an error reading them, not an empty list."
                    }
                },
                Some(Ok(l)) => rsx! {
                    BriefTable {
                        briefs: l.briefs,
                        admin,
                        on_changed: move |_| {
                            list.restart();
                            budget.restart();
                        },
                    }
                },
            }
        }
    }
}

#[component]
fn WorkerLine(report: Option<Result<BriefWorkerReport, String>>) -> Element {
    let (tone, text) = briefs::worker_line(report.as_ref());
    let class = match tone {
        Tone::Bad => "text-xs text-red-700",
        Tone::Warn => "text-xs text-amber-800",
        _ => "text-xs text-slate-500",
    };
    rsx! { span { class, role: "status", "{text}" } }
}

#[component]
fn BudgetLine(budget: Option<Result<BriefBudget, ServerFnError>>) -> Element {
    match budget {
        Some(Ok(b)) => rsx! {
            div { class: "mb-3 flex flex-wrap gap-x-4 gap-y-1 text-xs text-slate-500",
                span { "LLM spend on briefs today "
                    span { class: "font-mono text-slate-700", "${b.spent_usd}" }
                    " of "
                    span { class: "font-mono", "${b.cap_usd}" }
                }
                span { "Held for runs in progress " span { class: "font-mono", "${b.reserved_usd}" } }
                span { "Remaining " span { class: "font-mono text-slate-700", "${b.remaining_usd}" } }
                span { "Briefs today {b.briefs_today} of {b.daily_max}" }
                span { "Open {b.open} of {b.max_open}" }
            }
        },
        // Unknown is said as unknown, never as $0 spent.
        Some(Err(_)) => rsx! {
            div { class: "mb-3 text-xs text-red-600", "Today's brief spend is unavailable." }
        },
        None => rsx! { div { class: "mb-3 h-4" } },
    }
}

#[component]
fn NewBriefForm(
    budget: Option<BriefBudget>,
    worker_ok: bool,
    on_queued: EventHandler<()>,
) -> Element {
    let csrf = crate::csrf::use_csrf_state();
    let instruments = use_hook(briefs::instruments);
    let mut instrument = use_signal(|| {
        instruments
            .first()
            .map(|(id, _)| id.clone())
            .unwrap_or_default()
    });
    let mut objective = use_signal(String::new);
    let mut long_only = use_signal(|| true);
    let mut lineage = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let mut notice = use_signal(|| Option::<(bool, String)>::None);

    let (min, max) = budget
        .as_ref()
        .map(|b| (b.objective_min_chars, b.objective_max_chars))
        .unwrap_or((OBJECTIVE_MIN, OBJECTIVE_MAX));
    let crypto = instruments.iter().any(|(id, c)| *c && *id == instrument());
    let (count, fits) = briefs::objective_count(&objective(), min, max);
    let lineage_bad = {
        let l = lineage();
        !l.trim().is_empty() && contracts::brief_ops::strategy_id_shape(l.trim()).is_err()
    };
    let token = csrf.token().map(str::to_string);
    let can_submit = fits && !lineage_bad && worker_ok && !busy() && !csrf.is_pending();

    rsx! {
        form {
            class: "mb-4 grid gap-3 rounded-lg border border-slate-200 bg-slate-50 p-3",
            onsubmit: move |e| {
                e.prevent_default();
                if busy() || !can_submit { return; }
                busy.set(true);
                notice.set(None);
                let token = token.clone();
                let (inst, obj, lo) = (instrument(), objective(), long_only() || crypto);
                let lin = Some(lineage().trim().to_string()).filter(|s| !s.is_empty());
                spawn(async move {
                    match api::create_brief(inst, obj, lo, lin, token).await {
                        Ok(BriefActionOutcome::Ok { strategy_id, existing, .. }) => {
                            objective.set(String::new());
                            lineage.set(String::new());
                            on_queued.call(());
                            notice.set(Some((true, if existing {
                                format!("An open brief for this already exists ({strategy_id}); it is in the list below.")
                            } else {
                                format!("Queued as {strategy_id}.")
                            })));
                        }
                        Ok(BriefActionOutcome::Refused { message, .. }) => notice.set(Some((false, message))),
                        Ok(BriefActionOutcome::Unreachable) => notice.set(Some((
                            false,
                            "Could not reach the server. The brief MAY have been queued; check the list before trying again.".to_string(),
                        ))),
                        Err(e) => notice.set(Some((false, format!("Failed: {e}")))),
                    }
                    busy.set(false);
                });
            },
            div { class: "flex flex-wrap items-end gap-3",
                label { class: "flex flex-col text-xs font-medium text-slate-500",
                    "Instrument"
                    select {
                        class: "mt-1 rounded border border-slate-300 bg-white px-2 py-1 text-sm text-slate-800",
                        value: "{instrument}",
                        onchange: move |e| instrument.set(e.value()),
                        for (id, _) in instruments.iter() {
                            option { key: "{id}", value: "{id}", "{id}" }
                        }
                    }
                }
                label { class: "flex items-center gap-1 text-xs text-slate-600",
                    input {
                        r#type: "checkbox",
                        checked: long_only() || crypto,
                        disabled: crypto,
                        onchange: move |e| long_only.set(e.checked()),
                    }
                    "Long only"
                }
                if crypto {
                    span { class: "text-xs text-slate-500", "Crypto cannot be sold short at the broker." }
                } else if !long_only() {
                    span { class: "text-xs text-amber-800",
                        "The spec may sell short. Only symbols the broker marks shortable can trade short."
                    }
                }
            }
            label { class: "flex flex-col text-xs font-medium text-slate-500",
                div { class: "flex justify-between",
                    span { "Objective" }
                    span { class: if fits || objective().is_empty() { "font-mono text-slate-400" } else { "font-mono text-red-600" }, "{count}" }
                }
                textarea {
                    class: "mt-1 min-h-20 rounded border border-slate-300 bg-white px-2 py-1 text-sm text-slate-800",
                    placeholder: "e.g. Buy pullbacks to the 20-day mean in an uptrend; exit on a close below the 50-day mean.",
                    maxlength: "{max}",
                    value: "{objective}",
                    oninput: move |e| objective.set(e.value()),
                }
            }
            details { class: "text-xs text-slate-600",
                summary { class: "cursor-pointer", "Advanced: name the lineage" }
                label { class: "mt-2 flex flex-col text-xs font-medium text-slate-500",
                    "Lineage name (optional; otherwise derived from the instrument and objective)"
                    input {
                        r#type: "text",
                        class: "mt-1 w-72 rounded border border-slate-300 bg-white px-2 py-1 font-mono text-sm text-slate-800",
                        placeholder: "msft-pullback",
                        value: "{lineage}",
                        oninput: move |e| lineage.set(e.value()),
                    }
                }
                if lineage_bad {
                    p { class: "mt-1 text-red-600",
                        "3 to 51 lowercase letters, digits and dashes, starting and ending with a letter or digit."
                    }
                }
            }
            div { class: "flex flex-wrap items-center gap-3",
                button { r#type: "submit", disabled: !can_submit, class: BTN_PRIMARY,
                    if busy() { "Queuing…" } else { "Request authoring" }
                }
                if !worker_ok {
                    span { class: "text-xs text-slate-500", "Authoring is not running on this deployment, so a brief would wait until it expires." }
                }
                if let Some((good, text)) = notice() {
                    span { class: if good { "text-xs text-slate-600" } else { "text-xs text-red-600" }, role: "status", "{text}" }
                }
            }
        }
    }
}

#[component]
fn BriefTable(briefs: Vec<BriefView>, admin: bool, on_changed: EventHandler<()>) -> Element {
    if briefs.is_empty() {
        return rsx! {
            p { class: "text-sm text-slate-500", "No briefs yet." }
        };
    }
    rsx! {
        div { class: "overflow-x-auto",
            table { class: "min-w-full divide-y divide-slate-200 text-left text-sm",
                thead { class: "text-xs font-semibold uppercase text-slate-500",
                    tr {
                        th { class: "px-2 py-2", "Created" }
                        th { class: "px-2 py-2", "Instrument" }
                        th { class: "px-2 py-2", "Objective" }
                        th { class: "px-2 py-2", "Status" }
                        th { class: "px-2 py-2 text-right", "Runs" }
                        th { class: "px-2 py-2 text-right", "Cost" }
                        th { class: "px-2 py-2", "Result" }
                        th { class: "px-2 py-2" }
                    }
                }
                tbody { class: "divide-y divide-slate-100",
                    for b in briefs {
                        BriefRow { key: "{b.id}", b, admin, on_changed }
                    }
                }
            }
        }
    }
}

#[component]
fn BriefRow(b: BriefView, admin: bool, on_changed: EventHandler<()>) -> Element {
    let csrf = crate::csrf::use_csrf_state();
    let mut open = use_signal(|| false);
    let mut busy = use_signal(|| false);
    let mut error = use_signal(|| Option::<String>::None);
    let (tone, label, title) = briefs::status_chip(&b);
    let short: String = b.objective.chars().take(90).collect();
    let more = b.objective.chars().count() > 90;
    let token = csrf.token().map(str::to_string);
    let id = b.id.clone();
    rsx! {
        tr {
            td { class: "whitespace-nowrap px-2 py-2 text-xs text-slate-500", "{crate::ideas::utc_minute(&b.created_at)}" }
            td { class: "px-2 py-2 font-mono text-xs",
                "{b.instrument_id}"
                if b.long_only {
                    div { class: "font-sans text-[11px] text-slate-400", title: "Why: {b.long_only_reason}", "long only" }
                }
            }
            td { class: "max-w-md px-2 py-2 text-slate-700", title: "{b.objective}",
                "{short}" if more { "…" }
                div { class: "font-mono text-[11px] text-slate-400", "{b.strategy_id}" }
            }
            td { class: "px-2 py-2", span { class: chip_class(tone), title: "{title}", "{label}" } }
            td { class: "px-2 py-2 text-right font-mono text-xs", "{b.attempts}/{b.max_attempts}" }
            td { class: "px-2 py-2 text-right font-mono text-xs", "${b.cost_usd}" }
            td { class: "px-2 py-2 text-xs",
                if let Some(v) = b.latest.as_ref() {
                    Link { to: strategy_detail_href(&v.strategy_id), class: "text-brand-strong hover:underline",
                        "{briefs::verdict_line(v)}"
                    }
                } else if b.status == contracts::brief_ops::brief_status::FAILED {
                    span { class: "text-slate-500", "{briefs::reason_label(b.status_reason.as_deref())}" }
                }
                if let Some(c) = b.latest_error_class.as_deref() {
                    div { class: "mt-1 text-red-700", "Last run: {briefs::error_class_label(c)}" }
                }
                if let Some(c) = b.latest_brief_check.as_deref() {
                    div { class: "mt-1 font-semibold text-red-700", "{briefs::brief_check_label(c)}" }
                }
            }
            td { class: "whitespace-nowrap px-2 py-2 text-right",
                button {
                    r#type: "button",
                    class: BTN_ROW,
                    "aria-expanded": if open() { "true" } else { "false" },
                    onclick: move |_| open.set(!open()),
                    if open() { "Hide runs" } else { "Runs" }
                }
                if admin && briefs::can_cancel(&b) {
                    button {
                        r#type: "button",
                        class: "ml-1 {BTN_ROW}",
                        disabled: busy() || csrf.is_pending(),
                        onclick: move |_| {
                            let (id, token) = (id.clone(), token.clone());
                            busy.set(true);
                            spawn(async move {
                                match api::cancel_brief(id, token).await {
                                    Ok(BriefActionOutcome::Ok { .. }) => on_changed.call(()),
                                    Ok(BriefActionOutcome::Refused { message, .. }) => error.set(Some(message)),
                                    Ok(BriefActionOutcome::Unreachable) => error.set(Some("Could not reach the server; it MAY have been cancelled.".into())),
                                    Err(e) => error.set(Some(format!("Failed: {e}"))),
                                }
                                busy.set(false);
                            });
                        },
                        "Cancel"
                    }
                }
                if let Some(e) = error() {
                    div { class: "mt-1 text-xs text-red-600", "{e}" }
                }
            }
        }
        if open() {
            tr {
                td { class: "bg-slate-50 px-2 py-2", colspan: "8",
                    BriefRuns { id: b.id.clone() }
                }
            }
        }
    }
}

#[component]
fn BriefRuns(id: String) -> Element {
    let detail = use_resource(move || {
        let id = id.clone();
        async move { api::brief(id).await }
    });
    match detail() {
        None => rsx! { div { class: "text-xs text-slate-400", "Loading runs…" } },
        Some(Err(_)) => {
            rsx! { div { class: "text-xs text-red-700", "Could not load this brief's runs." } }
        }
        Some(Ok(d)) if d.runs.is_empty() => {
            rsx! { div { class: "text-xs text-slate-500", "No run yet." } }
        }
        Some(Ok(d)) => rsx! {
            div { class: "grid gap-2",
                for r in d.runs {
                    RunCard { key: "{r.run_id}", r }
                }
            }
        },
    }
}

#[component]
fn RunCard(r: BriefRunView) -> Element {
    let outcome = r.outcome.clone().unwrap_or_else(|| "running".into());
    let tokens = match (r.tokens_in, r.tokens_out) {
        (Some(i), Some(o)) => format!("{i} in / {o} out"),
        _ => "—".into(),
    };
    let turns: Vec<serde_json::Value> = r
        .transcript
        .as_ref()
        .and_then(|t| t.as_array().cloned())
        .unwrap_or_default();
    rsx! {
        div { class: "rounded-md border border-slate-200 bg-white p-2 text-xs text-slate-700",
            div { class: "flex flex-wrap items-baseline gap-x-3 gap-y-1",
                span { class: MICRO_LABEL, "Run {r.run_id}" }
                span { "{crate::ideas::utc_minute(&r.started_at)}" }
                span { class: "font-semibold", "{crate::components::ui::humanize(&outcome)}" }
                span { class: "font-mono",
                    "${r.cost_usd} of ${r.run_cap_usd}"
                    if r.cost_estimated { span { class: "text-amber-800", title: "The run stopped reporting, so its cap is counted until it does.", " (estimated)" } }
                }
                span { "tokens {tokens}" }
                if !r.models.is_empty() { span { class: "font-mono text-slate-500", "{r.models.join(\", \")}" } }
            }
            if let Some(c) = r.error_class.as_deref() {
                div { class: "mt-1 text-red-700", "{briefs::error_class_label(c)}" }
            }
            if let Some(v) = r.verdict.as_ref() {
                div { class: "mt-1", "{briefs::verdict_line(v)}" }
            }
            if let Some(c) = r.brief_check.as_deref() {
                div { class: "mt-1 font-semibold text-red-700", "{briefs::brief_check_label(c)}" }
            }
            if !turns.is_empty() {
                details { class: "mt-1",
                    summary { class: "cursor-pointer text-slate-500", "The agents' turns ({turns.len()})" }
                    for (i, t) in turns.iter().enumerate() {
                        div { key: "{i}", class: "mt-2 border-l-2 border-slate-200 pl-2",
                            div { class: "font-mono text-[11px] text-slate-500",
                                "{t[\"role\"].as_str().unwrap_or(\"?\")} · {t[\"model\"].as_str().unwrap_or(\"\")} · {t[\"tokens_out\"].as_u64().unwrap_or(0)} tokens out"
                            }
                            pre { class: "mt-1 max-h-64 overflow-auto whitespace-pre-wrap break-words text-[11px] text-slate-700",
                                "{t[\"output\"].as_str().unwrap_or(\"\")}"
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
    use contracts::brief_ops::RegistryVerdictView;

    fn run() -> BriefRunView {
        BriefRunView {
            run_id: 4,
            started_at: "2026-10-09T13:05:00Z".into(),
            finished_at: None,
            outcome: Some("lapsed".into()),
            run_cap_usd: "2".into(),
            cost_usd: "2".into(),
            cost_estimated: true,
            tokens_in: Some(1200),
            tokens_out: Some(300),
            models: vec!["frontier-x".into()],
            strategy_version: Some(2),
            error_class: Some("lease_lapsed".into()),
            brief_check: Some("short_side_on_long_only".into()),
            transcript: Some(serde_json::json!([
                {"role": "architect", "model": "frontier-x", "tokens_out": 300, "output": "<b>spec</b>"}
            ])),
            verdict: Some(RegistryVerdictView {
                strategy_id: "msft-us-1a2b".into(),
                version: 2,
                status: "rejected".into(),
                verdict: Some("Fail".into()),
                violations: vec!["MinTrades".into()],
                active: false,
            }),
        }
    }

    #[test]
    fn a_run_shows_its_cost_as_estimated_its_verdict_and_its_turns_escaped() {
        let html = crate::testing::render(RunCard, RunCardProps { r: run() });
        assert!(html.contains("$2 of $2"), "{html}");
        assert!(html.contains("(estimated)"));
        assert!(html.contains("the worker stopped reporting"));
        assert!(html.contains("gate: Min trades."), "{html}");
        assert!(html.contains("Do not activate it."));
        assert!(html.contains("turns (1)"));
        assert!(
            !html.contains("<b>spec</b>"),
            "model output is text, never markup"
        );
    }

    #[test]
    fn an_unreadable_budget_says_so_and_never_reads_as_zero() {
        let html = crate::testing::render(
            BudgetLine,
            BudgetLineProps {
                budget: Some(Err(ServerFnError::new("down"))),
            },
        );
        assert!(html.contains("unavailable"), "{html}");
        assert!(!html.contains("$0"));
    }
}
