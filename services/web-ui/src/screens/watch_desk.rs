//! The desk on `/watch` (DECISIONS 45): the notification area with its
//! recommendations, the desk's current read (direction, risk, news mood and
//! the "why" line), and the track record that grades every recommendation
//! against what SOXL did afterwards. Read-only: nothing here is an order or
//! sends one, and every recommendation is marked unvalidated.

use dioxus::prelude::*;
use rust_decimal::Decimal;

use contracts::watch::{
    DeskScores, Grade, MorningBrief, Recommendation, RecordAgent, RecordRow, RecordVersion, Sweep,
};

use crate::components::ui::{chip_class, format_et_day_hm, Tone};

pub fn action_label(a: &str) -> &'static str {
    match a {
        "consider_entry" => "Consider an entry",
        "no_new_entries" => "No new entries",
        "stay_flat" => "Stay flat",
        _ => "Wait",
    }
}

/// What each stance means, for its chip's hover (index-watch's decision
/// table, DECISIONS 32): two of them both mean "don't buy", for different
/// reasons, and the list read as flip-flopping without it.
pub fn action_hint(a: &str) -> &'static str {
    match a {
        "consider_entry" => "Direction strongly up and risk acceptable",
        "no_new_entries" => "Risk is elevated or worse, so no new entries whatever the direction",
        "stay_flat" => "Risk is acceptable but the direction is strongly down",
        _ => "Direction too weak either way to act on",
    }
}

pub fn action_tone(a: &str) -> Tone {
    match a {
        "consider_entry" => Tone::Up,
        "no_new_entries" => Tone::Warn,
        "stay_flat" => Tone::Down,
        _ => Tone::Neutral,
    }
}

pub fn risk_tone(level: &str) -> Tone {
    match level {
        "low" => Tone::Good,
        "normal" => Tone::Neutral,
        "elevated" => Tone::Warn,
        _ => Tone::Alarm,
    }
}

pub fn source_label(s: &str) -> &'static str {
    match s {
        "sweep" => "LLM sweep",
        _ => "Rules",
    }
}

/// `+2.50%` / `−1.10%`.
fn pct(d: Decimal) -> String {
    if d.is_sign_negative() && !d.is_zero() {
        format!("−{}%", d.abs())
    } else {
        format!("+{d}%")
    }
}

fn signed(d: Decimal) -> String {
    if d.is_sign_negative() && !d.is_zero() {
        format!("−{}", d.abs())
    } else {
        format!("+{d}")
    }
}

/// One grade in words: the index composite's move decides it, SOXL's is
/// beside it: `1d index +0.80% ✓ (SOXL +2.50%)`.
pub fn grade_text(g: &Grade) -> String {
    let mark = match g.hit {
        Some(true) => " ✓",
        Some(false) => " ✗",
        None => "",
    };
    match g.composite_return_pct {
        Some(c) => format!(
            "{} index {}{mark} (SOXL {})",
            g.horizon,
            pct(c),
            pct(g.return_pct)
        ),
        None => format!("{} SOXL {}{mark}", g.horizon, pct(g.return_pct)),
    }
}

/// A hit rate below this many graded calls is shown, but called too few.
pub const MIN_GRADED: i64 = 30;

/// Recommendations listed before "show all".
pub const RECS_SHOWN: usize = 1;

/// The one place the page states the desk's current read: the rules'
/// stance, risk and direction, and when they were read. The sections below
/// give the reasoning; the brief and the sweep keep their own calls, which
/// are theirs and can differ.
#[component]
pub fn StatusStrip(
    scores: Option<Result<crate::api::WatchScoresView, ServerFnError>>,
    now: i64,
) -> Element {
    let body = match scores {
        None => rsx! { span { class: "text-slate-500", "Loading the desk read…" } },
        Some(Err(_)) => {
            rsx! { span { class: "text-red-800", "Could not load the desk read. This is unknown, not all clear." } }
        }
        Some(Ok(v)) => match v.scores {
            None => {
                rsx! { span { class: "text-slate-500", "No desk read yet (WATCH_DESK_ENABLED is off, or the first tick has not run)." } }
            }
            Some(s) => {
                let dir = s
                    .direction
                    .as_ref()
                    .map(|d| format!("direction {} ({})", signed(d.value), d.horizon))
                    .unwrap_or_else(|| "direction: too few inputs".into());
                rsx! {
                    span { class: "text-xs font-semibold uppercase tracking-wide text-slate-500", "Desk read" }
                    span { class: chip_class(action_tone(&s.stance)), title: action_hint(&s.stance), "{action_label(&s.stance)}" }
                    span { class: chip_class(risk_tone(&s.risk.level)), "risk {s.risk.level}" }
                    span { class: "font-mono text-sm text-slate-800", "{dir}" }
                    span { class: "ml-auto text-xs text-slate-500", "rules · read {format_et_day_hm(s.as_of_ns, now)}" }
                }
            }
        },
    };
    rsx! {
        div { class: "mb-4 flex flex-wrap items-center gap-2 rounded-xl border border-slate-200 bg-white px-4 py-3 text-sm",
            role: "status",
            {body}
        }
    }
}

/// The desk's reasoning beside its recommendations.
#[component]
pub fn DeskSection(
    scores: Option<Result<crate::api::WatchScoresView, ServerFnError>>,
    recs: Option<Result<crate::api::WatchRecommendationsView, ServerFnError>>,
    sweeps: Option<Result<crate::api::WatchSweepsView, ServerFnError>>,
    flows: Option<Result<crate::api::WatchFlowsView, ServerFnError>>,
    earnings: Option<Result<crate::api::WatchEarningsView, ServerFnError>>,
    now: i64,
) -> Element {
    let all_recs = use_signal(|| false);
    rsx! {
        section { id: "desk", class: "mb-6 grid scroll-mt-16 gap-4 lg:grid-cols-3",
            div { class: "rounded-xl border border-slate-200 bg-white p-4",
                h2 { class: "mb-2 text-sm font-semibold text-slate-800", "Desk read" }
                match scores {
                    None => rsx! { p { class: "text-sm text-slate-500", "Loading…" } },
                    Some(Err(_)) => rsx! { p { class: "text-sm text-red-800", "Could not load the scores." } },
                    Some(Ok(v)) => match v.scores {
                        None => rsx! { p { class: "text-sm text-slate-500", "No scores yet (WATCH_DESK_ENABLED is off, or the first tick has not run)." } },
                        Some(s) => rsx! { ScoresView { scores: s, now } },
                    },
                }
                div { class: "mt-4 border-t border-slate-100 pt-3",
                    h3 { class: "mb-1 text-sm font-semibold text-slate-800", "Earnings" }
                    match earnings {
                        None => rsx! { p { class: "text-sm text-slate-500", "Loading…" } },
                        Some(Err(_)) => rsx! { p { class: "text-sm text-red-800", "Could not load earnings." } },
                        Some(Ok(v)) => rsx! {
                            for line in earnings_lines(v.earnings.as_ref()) {
                                p { class: "text-xs text-slate-700", "{line}" }
                            }
                        },
                    }
                }
                div { class: "mt-4 border-t border-slate-100 pt-3",
                    h3 { class: "mb-1 text-sm font-semibold text-slate-800", "Fund flows" }
                    match flows {
                        None => rsx! { p { class: "text-sm text-slate-500", "Loading…" } },
                        Some(Err(_)) => rsx! { p { class: "text-sm text-red-800", "Could not load the flows." } },
                        Some(Ok(v)) => rsx! {
                            for line in v.flows.iter().map(flow_line) {
                                p { class: "text-xs text-slate-700", "{line}" }
                            }
                            p { class: "mt-1 text-[11px] text-slate-500", "Short sales: FINRA's daily file, off-exchange trades only, mostly market makers hedging. Read the change from the fund's own average, not the level." }
                        },
                    }
                }
            }
            div { class: "flex flex-col gap-4 lg:col-span-2",
                div { class: "rounded-xl border border-slate-200 bg-white p-4",
                    div { class: "mb-2 flex items-center gap-2",
                        h2 { class: "text-sm font-semibold text-slate-800", "Recommendations" }
                        span { class: chip_class(Tone::Warn), title: "Not tested: every recommendation is graded against what SOXL did afterwards; see the track record",
                            "unvalidated"
                        }
                    }
                    p { class: "mb-2 text-xs text-slate-500",
                        "Nothing here places an order, and none of it has a proven record yet. Long-only: never SOXS. One is sent only when the desk's stance changes and holds, so an old newest entry means the stance has held, not that the desk stopped."
                    }
                    match recs {
                        None => rsx! { p { class: "text-sm text-slate-500", "Loading…" } },
                        Some(Err(_)) => rsx! { p { class: "text-sm text-red-800", "Could not load recommendations." } },
                        Some(Ok(v)) if v.recommendations.is_empty() => rsx! {
                            p { class: "text-sm text-slate-500", "No recommendations yet. One is sent when the desk's stance changes and holds." }
                        },
                        Some(Ok(v)) => {
                            let total = v.recommendations.len();
                            let newest = v.recommendations.iter().map(|r| r.issued_at_ns).max().unwrap_or_default();
                            let shown = if all_recs() { total } else { total.min(RECS_SHOWN) };
                            let latest = v
                                .recommendations
                                .iter()
                                .max_by_key(|r| r.issued_at_ns)
                                .map(|r| r.action.clone())
                                .unwrap_or_default();
                            // Folded to one line: the stance and its reasoning
                            // are the desk read's and the sweep's beside it
                            // (operator review 2026-12-16).
                            rsx! {
                                details { class: "group",
                                    summary { class: "flex cursor-pointer flex-wrap items-center gap-2 text-xs text-slate-700",
                                        span { class: "font-semibold", "Unchanged since {format_et_day_hm(newest, now)}" }
                                        span { class: chip_class(action_tone(&latest)), "{action_label(&latest)}" }
                                        span { class: "text-slate-500 group-open:hidden", "Show its reasoning" }
                                    }
                                    ul { class: "mt-1 divide-y divide-slate-100",
                                        for r in v.recommendations.iter().take(shown).cloned() {
                                            RecRow { key: "{r.id}", rec: r, now }
                                        }
                                    }
                                    if total > RECS_SHOWN {
                                        ShowMore { all: all_recs, total, shown: RECS_SHOWN }
                                    }
                                }
                            }
                        }
                    }
                }
                div { class: "rounded-xl border border-slate-200 bg-white p-4",
                    div { class: "mb-1 flex items-center gap-2",
                        h2 { class: "text-sm font-semibold text-slate-800", "LLM sweep" }
                        span { class: chip_class(Tone::Warn), title: "A model's read of the snapshot, graded like every recommendation", "unvalidated" }
                    }
                    match sweeps {
                        None => rsx! { p { class: "text-sm text-slate-500", "Loading…" } },
                        Some(Err(_)) => rsx! { p { class: "text-sm text-red-800", "Could not load the sweep." } },
                        Some(Ok(v)) if !v.enabled && v.sweeps.is_empty() => rsx! {
                            p { class: "text-sm text-slate-500", "Off (WATCH_SWEEP_ENABLED)." }
                        },
                        Some(Ok(v)) => rsx! { SweepView { sweeps: v.sweeps, now } },
                    }
                }
            }
        }
    }
}

/// "Show all N" / "Show fewer", under a list cut to its first few.
#[component]
pub fn ShowMore(all: Signal<bool>, total: usize, shown: usize) -> Element {
    rsx! {
        button {
            r#type: "button",
            class: "mt-2 rounded border border-slate-300 px-2 py-0.5 text-xs text-slate-700 hover:bg-slate-100",
            "aria-expanded": if all() { "true" } else { "false" },
            onclick: move |_| all.set(!all()),
            if all() { "Show the first {shown}" } else { "Show all {total}" }
        }
    }
}

/// The daily brief, folded to its headline and risk.
#[component]
pub fn BriefSection(
    morning: Option<Result<crate::api::WatchMorningView, ServerFnError>>,
    now: i64,
) -> Element {
    rsx! {
        section { id: "brief", class: "mb-6 scroll-mt-16 rounded-xl border border-slate-200 bg-white p-4",
            div { class: "mb-1 flex items-center gap-2",
                h2 { class: "text-sm font-semibold text-slate-800", "Daily brief" }
                span { class: "text-xs text-slate-500", "A report on what the desk saw, written before the open. It makes no call of its own." }
            }
            match morning {
                None => rsx! { p { class: "text-sm text-slate-500", "Loading…" } },
                Some(Err(_)) => rsx! { p { class: "text-sm text-red-800", "Could not load the brief." } },
                Some(Ok(v)) if !v.enabled && v.briefs.is_empty() => rsx! {
                    p { class: "text-sm text-slate-500", "Off (WATCH_MORNING_ENABLED)." }
                },
                Some(Ok(v)) => rsx! { MorningView { briefs: v.briefs, hour_pt: v.hour_pt, now } },
            }
        }
    }
}

#[component]
pub fn RecordSection(
    record: Option<Result<crate::api::WatchRecordView, ServerFnError>>,
) -> Element {
    rsx! {
        section { id: "record", class: "mb-6 scroll-mt-16 rounded-xl border border-slate-200 bg-white p-4",
            h2 { class: "mb-1 text-sm font-semibold text-slate-800", "Track record" }
            p { class: "mb-2 text-xs text-slate-500",
                "Each recommendation graded on the index composite (the constituents at the index weights) from the moment it was sent. Right means the composite rose after a consider, or did not rise after a stay flat or no new entries. A cell gives the count graded, the share right once there are {MIN_GRADED}, and the composite's mean move after, SOXL's beside it for reference. Each version of a source is judged on its own."
            }
            match record {
                None => rsx! { p { class: "text-sm text-slate-500", "Loading…" } },
                Some(Err(_)) => rsx! { p { class: "text-sm text-red-800", "Could not load the record." } },
                Some(Ok(v)) => rsx! { RecordView { view: v } },
            }
        }
    }
}

#[component]
fn ScoresView(scores: DeskScores, now: i64) -> Element {
    let s = scores;
    let dir = s.direction.clone();
    rsx! {
        p { class: "mb-3 text-sm text-slate-800", "{s.why}"
            span { class: "ml-1 text-xs text-slate-500", "({format_et_day_hm(s.as_of_ns, now)})" }
        }
        div { class: "mb-3",
            div { class: "text-xs font-semibold uppercase tracking-wide text-slate-500",
                match &dir {
                    Some(d) => rsx! { "Direction {signed(d.value)} ({d.horizon})" },
                    None => rsx! { "Direction: too few inputs" },
                }
            }
            if let Some(d) = dir {
                ul { class: "mt-1 space-y-0.5 text-xs",
                    for c in d.contributions.iter().cloned() {
                        li { key: "{c.name}", class: "flex gap-2",
                            span { class: "w-10 shrink-0 text-right font-mono", "{c.value}" }
                            span { class: "text-slate-700", title: "{c.observed}", "{c.name}" }
                        }
                    }
                }
                p { class: "mt-1 text-[11px] text-slate-400", "Equal weights, a starting guess; not a tested model." }
            }
        }
        div { class: "mb-3",
            div { class: "text-xs font-semibold uppercase tracking-wide text-slate-500", "Risk: the highest input" }
            ul { class: "mt-1 space-y-0.5 text-xs",
                for c in s.risk.contributions.iter().cloned() {
                    li { key: "{c.name}", class: "flex gap-2",
                        span { class: "w-16 shrink-0 {chip_class(risk_tone(&c.value))}", "{c.value}" }
                        span { class: "text-slate-700", "{c.name}: {c.observed}" }
                    }
                }
            }
        }
        div {
            div { class: "text-xs font-semibold uppercase tracking-wide text-slate-500", "News mood, 24h" }
            p { class: "mt-1 text-xs text-slate-700",
                match s.mood.value {
                    Some(v) => rsx! { span { class: "font-mono", "{signed(v)} " } },
                    None => rsx! { "no labelled news · " },
                }
                "{s.mood.positive} positive, {s.mood.neutral} neutral, {s.mood.negative} negative, {s.mood.major} major"
            }
        }
    }
}

/// The earnings panel's lines: the weight reporting within a week, each
/// report due in the next ten days, and the last few days' surprises.
pub fn earnings_lines(e: Option<&serde_json::Value>) -> Vec<String> {
    let Some(e) = e.filter(|v| !v.is_null()) else {
        return vec!["No earnings calendar yet.".into()];
    };
    let when = |t: &str| match t {
        "before_open" => "before the open",
        "after_close" => "after the close",
        "during_market" => "during the session",
        _ => "time not given",
    };
    let mut out = Vec::new();
    if let Some(w) = e["index_weight_reporting_next_7_days_pct"].as_str() {
        out.push(format!("{w}% of the index reports within 7 days."));
    }
    for r in e["upcoming_next_10_days"].as_array().into_iter().flatten() {
        out.push(format!(
            "{} ({}%): {} {}",
            r["symbol"].as_str().unwrap_or("?"),
            r["weight_pct"].as_str().unwrap_or("?"),
            r["date"].as_str().unwrap_or("?"),
            when(r["time"].as_str().unwrap_or(""))
        ));
    }
    for r in e["reported_last_5_days"].as_array().into_iter().flatten() {
        let s = r["eps_surprise_pct"]
            .as_str()
            .map(|p| {
                format!(
                    "EPS {}{p}% vs estimate",
                    if p.starts_with('-') { "" } else { "+" }
                )
            })
            .unwrap_or_else(|| "no estimate to compare".into());
        out.push(format!(
            "{} reported {}: {s}",
            r["symbol"].as_str().unwrap_or("?"),
            r["date"].as_str().unwrap_or("?")
        ));
    }
    if out.is_empty() {
        out.push("No reports in the window.".into());
    }
    out
}

/// One fund's flows as a line: relative volume, and the latest off-exchange
/// short-sale share against its own average.
pub fn flow_line(f: &serde_json::Value) -> String {
    let sym = f["symbol"].as_str().unwrap_or("?");
    let vol = f["rel_volume"]
        .as_str()
        .map(|v| format!("volume {v}x pace"))
        .unwrap_or_else(|| "volume —".into());
    let short = &f["short_sales"];
    let shorts = match (
        short["off_exchange_short_share_pct"].as_str(),
        short["day"].as_str(),
    ) {
        (Some(p), Some(d)) => match short["average_prior_sessions_pct"].as_str() {
            Some(a) => format!("short sales {p}% of off-exchange volume on {d} (avg {a}%)"),
            None => format!("short sales {p}% of off-exchange volume on {d}"),
        },
        _ => "short sales: no data yet".into(),
    };
    if f["rel_volume"].is_null() && sym == "INDEX STOCKS" {
        let names = |k: &str| {
            short[k]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|n| {
                            Some(format!(
                                "{} {}% (avg {}%)",
                                n["symbol"].as_str()?,
                                n["share_pct"].as_str()?,
                                n["own_average_pct"].as_str()?
                            ))
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default()
        };
        let (up, down) = (
            names("heavy_names_rising_most"),
            names("heavy_names_falling_most"),
        );
        let mut line = format!("Index stocks (weighted): {shorts}");
        if !up.is_empty() {
            line.push_str(&format!(" · rising: {up}"));
        }
        if !down.is_empty() {
            line.push_str(&format!(" · falling: {down}"));
        }
        return line;
    }
    format!("{sym}: {vol} · {shorts}")
}

/// The newest written brief and, when the newest attempt did not finish
/// with one, what happened to it.
pub fn latest_brief(briefs: &[MorningBrief]) -> (Option<&MorningBrief>, Option<String>) {
    let brief = briefs
        .iter()
        .find(|b| b.state == "done" && b.output.is_some());
    let note = briefs.first().and_then(|b| match b.state.as_str() {
        "claimed" => Some("Today's brief is being written.".to_string()),
        "failed" => Some(format!(
            "The last attempt failed ({}); it retries up to three times a day.",
            b.error.as_deref().unwrap_or("unknown")
        )),
        _ => None,
    });
    (brief, note)
}

#[component]
fn MorningView(briefs: Vec<MorningBrief>, hour_pt: u32, now: i64) -> Element {
    let (brief, note) = latest_brief(&briefs);
    let section = |title: &'static str, items: Vec<String>| {
        rsx! {
            if !items.is_empty() {
                div {
                    p { class: "font-semibold text-slate-700", "{title}" }
                    ul { class: "list-disc pl-4", for i in items { li { "{i}" } } }
                }
            }
        }
    };
    rsx! {
        if let Some(n) = note {
            p { class: "mb-1 text-xs text-slate-500", "{n}" }
        }
        match brief.and_then(|b| b.output.clone().map(|o| (b.clone(), o))) {
            None => rsx! { p { class: "text-sm text-slate-500", "No brief yet. The next is written from {hour_pt}:00 Pacific." } },
            Some((b, o)) => rsx! {
                details { class: "group",
                    summary { class: "flex cursor-pointer list-none flex-wrap items-center gap-2",
                        span { class: chip_class(risk_tone(&o.risk_level)), "Risk {o.risk_level}" }
                        span { class: "text-sm font-semibold text-slate-900", "{o.headline}" }
                        span { class: "ml-auto text-xs text-slate-500", "{b.day}" }
                        span { class: "w-full text-xs text-brand-strong group-open:hidden", "Read the brief" }
                    }
                    p { class: "mt-1 text-sm text-slate-800", "{o.summary}" }
                    div { class: "mt-2 grid gap-3 text-xs text-slate-600 md:grid-cols-3",
                        {section("Overnight", o.overnight.clone())}
                        {section("Watch today", o.watch_today.clone())}
                        {section("Risks", o.risks.clone())}
                    }
                    p { class: "mt-2 text-xs text-slate-500",
                        "{format_et_day_hm(b.created_at_ns, now)} · {b.model.clone().unwrap_or_default()} · ${b.cost_usd.round_dp(4)}"
                    }
                }
            },
        }
    }
}

/// The latest read and, when the newest sweep did not finish with one, what
/// happened to it.
pub fn latest_read(sweeps: &[Sweep]) -> (Option<&Sweep>, Option<String>) {
    let read = sweeps
        .iter()
        .find(|s| s.state == "done" && s.output.is_some());
    let note = sweeps.first().and_then(|s| match s.state.as_str() {
        "claimed" => Some("A sweep is running.".to_string()),
        "failed" => Some(format!(
            "The last sweep failed ({}).",
            s.error.as_deref().unwrap_or("unknown")
        )),
        _ => None,
    });
    (read, note)
}

#[component]
fn SweepView(sweeps: Vec<Sweep>, now: i64) -> Element {
    let (read, note) = latest_read(&sweeps);
    rsx! {
        if let Some(n) = note {
            p { class: "mb-1 text-xs text-slate-500", "{n}" }
        }
        match read.and_then(|s| s.output.clone().map(|o| (s.clone(), o))) {
            None => rsx! { p { class: "text-sm text-slate-500", "No read yet. The first runs within half an hour." } },
            Some((s, o)) => rsx! {
                div { class: "flex flex-wrap items-center gap-2",
                    span { class: chip_class(action_tone(&o.action)), title: action_hint(&o.action), "{action_label(&o.action)}" }
                    span { class: chip_class(risk_tone(&o.risk_level)), "Risk {o.risk_level}" }
                    span { class: "text-xs text-slate-500", "{o.horizon}" }
                }
                p { class: "mt-1 text-sm text-slate-800", "{o.thesis}" }
                if !o.invalidation.is_empty() {
                    div { class: "mt-1 text-xs text-slate-600",
                        p { class: "font-semibold", "Wrong if" }
                        ul { class: "list-disc pl-4",
                            for e in o.invalidation.iter() { li { "{e.trim_end_matches(['.', ';', ' '])}" } }
                        }
                    }
                }
                p { class: "mt-1 text-xs text-slate-500",
                    "{format_et_day_hm(s.created_at_ns, now)} · {s.tier} · {s.model.clone().unwrap_or_default()} · ${s.cost_usd.round_dp(4)} · {s.wake}"
                }
            },
        }
    }
}

#[component]
fn RecRow(rec: Recommendation, now: i64) -> Element {
    let r = rec;
    rsx! {
        li { class: "py-2",
            div { class: "flex flex-wrap items-center gap-2",
                span { class: chip_class(action_tone(&r.action)), title: action_hint(&r.action), "{action_label(&r.action)}" }
                span { class: "text-xs text-slate-500", "{source_label(&r.source)} · {r.horizon} · SOXL {r.soxl_price}" }
                span { class: "ml-auto text-xs text-slate-500", "{format_et_day_hm(r.issued_at_ns, now)}" }
            }
            p { class: "mt-0.5 text-sm text-slate-800", "{r.why}" }
            if !r.evidence_for.is_empty() || !r.evidence_against.is_empty() {
                details { class: "mt-1 text-xs text-slate-600",
                    summary { class: "cursor-pointer text-slate-500", "Evidence and what would prove it wrong" }
                    if !r.evidence_for.is_empty() {
                        p { class: "mt-1 font-semibold", "For" }
                        ul { class: "list-disc pl-4", for e in r.evidence_for.iter() { li { "{e}" } } }
                    }
                    if !r.evidence_against.is_empty() {
                        p { class: "mt-1 font-semibold", "Against" }
                        ul { class: "list-disc pl-4", for e in r.evidence_against.iter() { li { "{e}" } } }
                    }
                    if !r.invalidation.is_empty() {
                        p { class: "mt-1 font-semibold", "Wrong if" }
                        ul { class: "list-disc pl-4", for e in r.invalidation.iter() { li { "{e}" } } }
                    }
                }
            }
            if !r.grades.is_empty() {
                p { class: "mt-1 font-mono text-xs text-slate-600",
                    {r.grades.iter().map(grade_text).collect::<Vec<_>>().join(" · ")}
                }
            }
        }
    }
}

/// The horizons in the order they come due.
const HORIZON_ORDER: [&str; 4] = ["1h", "close", "1d", "5d"];

/// One row of the pivoted record: source, version, recommendation, a cell per
/// horizon.
pub type RecordLine = (String, Option<i32>, String, Vec<Option<RecordRow>>);

/// The record as one row per source, version and recommendation, its horizons
/// as columns: (source, version, action, one cell per horizon in `horizons`).
pub fn pivot_record(rows: &[RecordRow]) -> (Vec<String>, Vec<RecordLine>) {
    let mut horizons: Vec<String> = HORIZON_ORDER
        .iter()
        .filter(|h| rows.iter().any(|r| r.horizon == **h))
        .map(|h| h.to_string())
        .collect();
    for r in rows {
        if !horizons.contains(&r.horizon) {
            horizons.push(r.horizon.clone());
        }
    }
    let mut keys: Vec<(String, Option<i32>, String)> = Vec::new();
    for r in rows {
        let k = (r.source.clone(), r.version, r.action.clone());
        if !keys.contains(&k) {
            keys.push(k);
        }
    }
    let table = keys
        .into_iter()
        .map(|(source, version, action)| {
            let cells = horizons
                .iter()
                .map(|h| {
                    rows.iter()
                        .find(|r| {
                            r.source == source
                                && r.version == version
                                && r.action == action
                                && &r.horizon == h
                        })
                        .cloned()
                })
                .collect();
            (source, version, action, cells)
        })
        .collect();
    (horizons, table)
}

/// A cell's first line: how many were graded and, from [`MIN_GRADED`] on,
/// the share right. A call that cannot be right or wrong says so.
pub fn record_count(r: &RecordRow) -> String {
    match r.hit_rate_pct {
        None => format!("no call · n={}", r.graded),
        Some(_) if r.graded < MIN_GRADED => format!("n={}", r.graded),
        Some(h) => format!("{h}% right · n={}", r.graded),
    }
}

pub fn version_label(v: Option<i32>) -> String {
    v.map_or_else(|| "not stored".into(), |v| format!("v{v}"))
}

/// The rows of the versions running now, and the rest. A core-api that sends
/// no versions gives everything as current, as before.
pub fn split_record(
    rows: Vec<RecordRow>,
    versions: &[RecordVersion],
) -> (Vec<RecordRow>, Vec<RecordRow>) {
    rows.into_iter().partition(|r| {
        versions.is_empty()
            || versions
                .iter()
                .any(|v| v.current && v.source == r.source && v.version == r.version)
    })
}

/// The current versions nothing has graded yet.
pub fn ungraded<'a>(
    current: &[RecordRow],
    versions: &'a [RecordVersion],
) -> Vec<&'a RecordVersion> {
    versions
        .iter()
        .filter(|v| {
            v.current
                && !current
                    .iter()
                    .any(|r| r.source == v.source && r.version == v.version)
        })
        .collect()
}

/// (version, tier, how many agents) where one version's tier ran more than
/// one agent: its prompt, model or settings changed without a new version,
/// so its record mixes them.
pub fn mixed_agents(agents: &[RecordAgent]) -> Vec<(i32, String, usize)> {
    let mut counts: std::collections::BTreeMap<(i32, String), usize> = Default::default();
    for a in agents {
        *counts.entry((a.version, a.tier.clone())).or_default() += 1;
    }
    counts
        .into_iter()
        .rev()
        .filter(|(_, n)| *n > 1)
        .map(|((v, t), n)| (v, t, n))
        .collect()
}

#[component]
fn RecordView(view: crate::api::WatchRecordView) -> Element {
    let (current, older) = split_record(view.record, &view.versions);
    let waiting: Vec<String> = ungraded(&current, &view.versions)
        .iter()
        .map(|v| format!("{} {}", source_label(&v.source), version_label(v.version)))
        .collect();
    let mixed = mixed_agents(&view.agents);
    rsx! {
        for (version, tier, n) in mixed {
            p { key: "{version}-{tier}", class: "mb-2 text-sm text-amber-800",
                "Sweep v{version}'s {tier} tier ran under {n} different prompts, models or settings, so its record mixes them. Start a new version in the pre-registration."
            }
        }
        if current.is_empty() && waiting.is_empty() {
            p { class: "text-sm text-slate-500", "Nothing graded yet." }
        }
        if !current.is_empty() {
            RecordTable { rows: current }
        }
        for w in waiting {
            p { key: "{w}", class: "mt-2 text-sm text-slate-500", "{w}: nothing graded yet." }
        }
        if !older.is_empty() {
            details { class: "mt-3 text-sm text-slate-700",
                summary { class: "cursor-pointer text-xs text-slate-600", "Earlier versions" }
                RecordTable { rows: older }
            }
        }
        if !view.agents.is_empty() {
            details { class: "mt-3 text-sm text-slate-700",
                summary { class: "cursor-pointer text-xs text-slate-600", "Agents behind the sweeps" }
                AgentTable { agents: view.agents }
            }
        }
    }
}

#[component]
fn AgentTable(agents: Vec<RecordAgent>) -> Element {
    rsx! {
        p { class: "my-1 text-xs text-slate-500",
            "An agent is one exact prompt, model and settings. Counted from the sweeps that stored theirs."
        }
        div { class: "overflow-x-auto",
            table { class: "w-full text-sm",
                thead { class: "text-left text-xs uppercase tracking-wide text-slate-500",
                    tr {
                        th { class: "px-2 py-1", "Version" }
                        th { class: "px-2 py-1", "Tier" }
                        th { class: "px-2 py-1", "Model" }
                        th { class: "px-2 py-1", "Agent" }
                        th { class: "px-2 py-1 text-right", "Sweeps" }
                        th { class: "px-2 py-1 text-right", "Right at 1d" }
                    }
                }
                tbody { class: "divide-y divide-slate-100",
                    for a in agents {
                        tr { key: "{a.version}-{a.id}",
                            td { class: "px-2 py-1.5 font-mono text-xs", "v{a.version}" }
                            td { class: "px-2 py-1.5", "{a.tier}" }
                            td { class: "px-2 py-1.5", "{a.model}" }
                            td { class: "px-2 py-1.5 font-mono text-xs", "{a.id}" }
                            td { class: "px-2 py-1.5 text-right font-mono text-xs", "{a.runs}" }
                            td { class: "px-2 py-1.5 text-right font-mono text-xs", "{a.hits_1d} of {a.calls_1d}" }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn RecordTable(rows: Vec<RecordRow>) -> Element {
    let (horizons, table) = pivot_record(&rows);
    rsx! {
        div { class: "overflow-x-auto",
            table { class: "w-full text-sm",
                thead { class: "text-left text-xs uppercase tracking-wide text-slate-500",
                    tr {
                        th { class: "px-2 py-1", "Source" }
                        th { class: "px-2 py-1", "Version" }
                        th { class: "px-2 py-1", "Recommendation" }
                        for h in horizons.iter() {
                            th { key: "{h}", class: "px-2 py-1 text-right", "{h}" }
                        }
                    }
                }
                tbody { class: "divide-y divide-slate-100",
                    for (source, version, action, cells) in table {
                        tr { key: "{source}-{version:?}-{action}",
                            td { class: "px-2 py-1.5 align-top", "{source_label(&source)}" }
                            td { class: "px-2 py-1.5 align-top font-mono text-xs", "{version_label(version)}" }
                            td { class: "px-2 py-1.5 align-top", "{action_label(&action)}" }
                            for (i, c) in cells.into_iter().enumerate() {
                                td { key: "{i}", class: "px-2 py-1.5 text-right align-top font-mono text-xs",
                                    match c {
                                        None => rsx! { span { class: "text-slate-400", "—" } },
                                        Some(r) => rsx! {
                                            div { class: "whitespace-nowrap text-slate-700", "{record_count(&r)}" }
                                            div { class: "whitespace-nowrap {crate::screens::watch::sign_class(r.mean_composite_return_pct)}",
                                                {r.mean_composite_return_pct.map(pct).unwrap_or_else(|| "—".into())}
                                            }
                                            div { class: "whitespace-nowrap text-slate-400", title: "SOXL's mean move after, for reference",
                                                {format!("SOXL {}", r.mean_return_pct.map(pct).unwrap_or_else(|| "—".into()))}
                                            }
                                        },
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
    use rust_decimal_macros::dec;

    #[test]
    fn a_grade_reads_as_horizon_move_and_mark() {
        let g = Grade {
            horizon: "1d".into(),
            at_ns: 0,
            price: dec!(41),
            return_pct: dec!(2.50),
            hit: Some(true),
            composite_return_pct: Some(dec!(0.80)),
            constituents_used: Some(29),
        };
        assert_eq!(grade_text(&g), "1d index +0.80% ✓ (SOXL +2.50%)");
        let g = Grade {
            return_pct: dec!(-1.1),
            hit: None,
            composite_return_pct: None,
            ..g
        };
        assert_eq!(grade_text(&g), "1d SOXL −1.1%");
        assert_eq!(action_label("stay_flat"), "Stay flat");
        assert_eq!(action_label("anything"), "Wait");
    }

    #[test]
    fn a_recommendation_renders_unvalidated_with_its_evidence_and_grades() {
        let r = Recommendation {
            id: 1,
            source: "rules".into(),
            action: "consider_entry".into(),
            horizon: "1-5d".into(),
            why: "Consider an entry: direction +55 (1-5d).".into(),
            evidence_for: vec!["Above 20-day average +60".into()],
            evidence_against: vec![],
            invalidation: vec!["Direction falls under +20".into()],
            issued_at_ns: 0,
            expires_at_ns: None,
            soxl_price: dec!(40),
            model: None,
            grades: vec![Grade {
                horizon: "1h".into(),
                at_ns: 0,
                price: dec!(41),
                return_pct: dec!(2.50),
                hit: Some(true),
                composite_return_pct: Some(dec!(0.80)),
                constituents_used: Some(29),
            }],
        };
        let html = crate::testing::render(RecRow, RecRowProps { rec: r, now: 0 });
        assert!(html.contains("Consider an entry"));
        assert!(html.contains("Direction falls under +20"));
        assert!(html.contains("1h index +0.80% ✓ (SOXL +2.50%)"));
        assert!(html.contains("SOXL 40"));
    }

    fn rec_row(
        source: &str,
        action: &str,
        horizon: &str,
        graded: i64,
        hit: Option<Decimal>,
    ) -> RecordRow {
        RecordRow {
            source: source.into(),
            version: Some(9),
            action: action.into(),
            horizon: horizon.into(),
            graded,
            hits: 0,
            hit_rate_pct: hit,
            mean_return_pct: Some(dec!(-0.76)),
            mean_composite_return_pct: Some(dec!(-0.28)),
        }
    }

    #[test]
    fn the_record_pivots_to_one_row_per_call_with_horizons_due_in_order() {
        let rows = vec![
            rec_row("rules", "no_new_entries", "1d", 1, Some(dec!(0))),
            rec_row("rules", "no_new_entries", "1h", 1, Some(dec!(100))),
            rec_row("rules", "wait", "1h", 1, None),
            rec_row("sweep", "no_new_entries", "close", 1, Some(dec!(100))),
        ];
        let (horizons, table) = pivot_record(&rows);
        assert_eq!(horizons, vec!["1h", "close", "1d"]);
        assert_eq!(table.len(), 3);
        assert_eq!(
            (table[0].0.as_str(), table[0].2.as_str()),
            ("rules", "no_new_entries")
        );
        assert!(table[0].3[0].is_some() && table[0].3[1].is_none() && table[0].3[2].is_some());
        assert_eq!(table[2].0, "sweep");
    }

    fn version(source: &str, v: i32, current: bool) -> RecordVersion {
        RecordVersion {
            source: source.into(),
            version: Some(v),
            current,
            recommendations: 1,
        }
    }

    #[test]
    fn versions_are_never_pooled_and_an_ungraded_one_says_so() {
        let mut old = rec_row("sweep", "wait", "1d", 4, None);
        old.version = Some(8);
        let rows = vec![rec_row("rules", "wait", "1d", 1, None), old];
        let versions = [
            version("rules", 9, true),
            version("sweep", 9, true),
            version("sweep", 8, false),
        ];
        assert_eq!(pivot_record(&rows).1.len(), 2);
        let (current, older) = split_record(rows.clone(), &versions);
        assert_eq!((current.len(), older.len()), (1, 1));
        assert_eq!(older[0].version, Some(8));
        let html = crate::testing::render(
            RecordView,
            RecordViewProps {
                view: crate::api::WatchRecordView {
                    record: rows.clone(),
                    versions: versions.to_vec(),
                    agents: vec![],
                },
            },
        );
        assert!(html.contains("v9: nothing graded yet."), "{html}");
        assert!(html.contains("Earlier versions") && html.contains("v8"));
        // An older core-api sends no versions: everything shows, as before.
        assert_eq!(split_record(rows, &[]).0.len(), 2);
    }

    #[test]
    fn two_agents_in_one_versions_tier_are_called_out() {
        let agent = |tier: &str, id: &str| RecordAgent {
            version: 9,
            tier: tier.into(),
            id: id.into(),
            model: "m".into(),
            runs: 3,
            calls_1d: 2,
            hits_1d: 1,
        };
        let one_each = vec![agent("cheap", "a"), agent("frontier", "b")];
        assert!(mixed_agents(&one_each).is_empty());
        let mut mixed = one_each;
        mixed.push(agent("cheap", "c"));
        assert_eq!(mixed_agents(&mixed), vec![(9, "cheap".to_string(), 2)]);
        let html = crate::testing::render(
            RecordView,
            RecordViewProps {
                view: crate::api::WatchRecordView {
                    record: vec![],
                    versions: vec![],
                    agents: mixed,
                },
            },
        );
        assert!(html.contains("cheap tier ran under 2 different"), "{html}");
        assert!(html.contains("1 of 2"));
    }

    #[test]
    fn a_record_cell_counts_first_and_names_a_share_only_from_thirty() {
        assert_eq!(
            record_count(&rec_row("rules", "wait", "1h", 1, None)),
            "no call · n=1"
        );
        assert_eq!(
            record_count(&rec_row("rules", "x", "1h", 1, Some(dec!(100)))),
            "n=1"
        );
        assert_eq!(
            record_count(&rec_row("rules", "x", "1h", 30, Some(dec!(56.7)))),
            "56.7% right · n=30"
        );
    }

    #[test]
    fn the_latest_read_skips_a_failed_or_running_sweep_and_says_so() {
        use rust_decimal::Decimal;
        let sw = |id: i64, state: &str, output: bool| Sweep {
            id,
            created_at_ns: 0,
            state: state.into(),
            tier: "cheap".into(),
            wake: "schedule".into(),
            output: output.then(|| contracts::watch::SweepOutput {
                risk_level: "elevated".into(),
                action: "wait".into(),
                horizon: "1-5d".into(),
                thesis: "t".into(),
                evidence_for: vec![],
                evidence_against: vec![],
                invalidation: vec![],
                expires_in_mins: 60,
            }),
            cost_usd: Decimal::ZERO,
            model: None,
            error: (state == "failed").then(|| "unparseable".into()),
            recommendation_id: None,
        };
        let list = vec![sw(3, "failed", false), sw(2, "done", true)];
        let (read, note) = latest_read(&list);
        assert_eq!(read.map(|s| s.id), Some(2));
        assert_eq!(
            note.as_deref(),
            Some("The last sweep failed (unparseable).")
        );
        let list = vec![sw(4, "claimed", false)];
        let (read, note) = latest_read(&list);
        assert!(read.is_none());
        assert_eq!(note.as_deref(), Some("A sweep is running."));
        assert_eq!(latest_read(&[sw(5, "done", true)]).1, None);
    }

    #[test]
    fn the_latest_brief_skips_a_failed_attempt_and_says_so() {
        let b = |id: i64, state: &str, done: bool| MorningBrief {
            id,
            day: "2026-12-01".into(),
            created_at_ns: 0,
            state: state.into(),
            output: done.then(|| contracts::watch::MorningOutput {
                headline: "h".into(),
                summary: "s".into(),
                risk_level: "extreme".into(),
                overnight: vec![],
                watch_today: vec![],
                risks: vec![],
            }),
            cost_usd: Decimal::ZERO,
            model: None,
            error: (state == "failed").then(|| "unparseable".into()),
        };
        let list = vec![b(2, "failed", false), b(1, "done", true)];
        let (brief, note) = latest_brief(&list);
        assert_eq!(brief.map(|x| x.id), Some(1));
        assert!(note.unwrap().contains("unparseable"));
        assert_eq!(latest_brief(&[b(3, "done", true)]).1, None);
    }

    #[test]
    fn a_flow_line_reads_volume_and_short_share_against_its_average() {
        let f = serde_json::json!({
            "symbol": "SOXS", "rel_volume": "2.4",
            "short_sales": { "day": "2026-11-30", "off_exchange_short_share_pct": "52.1", "average_prior_sessions_pct": "41.3", "prior_sessions": 20 }
        });
        assert_eq!(
            flow_line(&f),
            "SOXS: volume 2.4x pace · short sales 52.1% of off-exchange volume on 2026-11-30 (avg 41.3%)"
        );
        let empty =
            serde_json::json!({ "symbol": "SOXL", "rel_volume": null, "short_sales": null });
        assert_eq!(
            flow_line(&empty),
            "SOXL: volume — · short sales: no data yet"
        );
    }

    #[test]
    fn the_index_stocks_line_names_the_heavy_movers() {
        let f = serde_json::json!({
            "symbol": "INDEX STOCKS", "role": "x",
            "short_sales": {
                "day": "2026-11-30", "off_exchange_short_share_pct": "54", "average_prior_sessions_pct": "42",
                "heavy_names_rising_most": [{ "symbol": "NVDA", "share_pct": "60", "own_average_pct": "40" }],
                "heavy_names_falling_most": []
            }
        });
        assert_eq!(
            flow_line(&f),
            "Index stocks (weighted): short sales 54% of off-exchange volume on 2026-11-30 (avg 42%) · rising: NVDA 60% (avg 40%)"
        );
    }

    #[test]
    fn earnings_lines_read_the_week_the_reports_and_the_surprises() {
        let e = serde_json::json!({
            "today": "2026-12-01",
            "index_weight_reporting_next_7_days_pct": "8.21",
            "upcoming_next_10_days": [{ "symbol": "NVDA", "weight_pct": "8.21", "date": "2026-12-02", "time": "after_close" }],
            "reported_last_5_days": [{ "symbol": "AMD", "date": "2026-11-30", "eps_surprise_pct": "10" }]
        });
        assert_eq!(
            earnings_lines(Some(&e)),
            vec![
                "8.21% of the index reports within 7 days.",
                "NVDA (8.21%): 2026-12-02 after the close",
                "AMD reported 2026-11-30: EPS +10% vs estimate",
            ]
        );
        assert_eq!(earnings_lines(None), vec!["No earnings calendar yet."]);
    }
}
