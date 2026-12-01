//! The desk on `/watch` (DECISIONS 45): the notification area with its
//! recommendations, the desk's current read (direction, risk, news mood and
//! the "why" line), and the track record that grades every recommendation
//! against what SOXL did afterwards. Read-only: nothing here is an order or
//! sends one, and every recommendation is marked unvalidated.

use dioxus::prelude::*;
use rust_decimal::Decimal;

use contracts::watch::{DeskScores, Grade, MorningBrief, Recommendation, RecordRow, Sweep};

use crate::components::ui::{chip_class, format_et_day_hm, Tone};

pub fn action_label(a: &str) -> &'static str {
    match a {
        "consider_entry" => "Consider an entry",
        "no_new_entries" => "No new entries",
        "stay_flat" => "Stay flat",
        _ => "Wait",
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

#[component]
pub fn DeskSection(
    scores: Option<Result<crate::api::WatchScoresView, ServerFnError>>,
    recs: Option<Result<crate::api::WatchRecommendationsView, ServerFnError>>,
    record: Option<Result<crate::api::WatchRecordView, ServerFnError>>,
    sweeps: Option<Result<crate::api::WatchSweepsView, ServerFnError>>,
    morning: Option<Result<crate::api::WatchMorningView, ServerFnError>>,
    flows: Option<Result<crate::api::WatchFlowsView, ServerFnError>>,
    earnings: Option<Result<crate::api::WatchEarningsView, ServerFnError>>,
    now: i64,
) -> Element {
    rsx! {
        section { class: "mb-6 rounded-xl border border-slate-200 bg-white p-4",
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
        section { class: "mb-6 grid gap-4 lg:grid-cols-3",
            div { class: "rounded-xl border border-slate-200 bg-white p-4 lg:col-span-2",
                div { class: "mb-2 flex items-center gap-2",
                    h2 { class: "text-sm font-semibold text-slate-800", "Notifications" }
                    span { class: chip_class(Tone::Warn), title: "Not tested: every recommendation is graded against what SOXL did afterwards; see the track record",
                        "unvalidated"
                    }
                }
                p { class: "mb-2 text-xs text-slate-500",
                    "Recommendations only. Nothing here places an order, and none of it has a proven record yet. Long-only: never SOXS."
                }
                match recs {
                    None => rsx! { p { class: "text-sm text-slate-500", "Loading…" } },
                    Some(Err(_)) => rsx! { p { class: "text-sm text-red-800", "Could not load recommendations." } },
                    Some(Ok(v)) if v.recommendations.is_empty() => rsx! {
                        p { class: "text-sm text-slate-500", "No recommendations yet. One is sent when the desk's stance changes and holds." }
                    },
                    Some(Ok(v)) => rsx! {
                        ul { class: "divide-y divide-slate-100",
                            for r in v.recommendations.iter().cloned() {
                                RecRow { key: "{r.id}", rec: r, now }
                            }
                        }
                    },
                }
            }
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
                div { class: "mt-4 border-t border-slate-100 pt-3",
                    div { class: "mb-1 flex items-center gap-2",
                        h3 { class: "text-sm font-semibold text-slate-800", "LLM sweep" }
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
        section { class: "mb-6 rounded-xl border border-slate-200 bg-white p-4",
            h2 { class: "mb-1 text-sm font-semibold text-slate-800", "Track record" }
            p { class: "mb-2 text-xs text-slate-500",
                "Each recommendation graded on the index composite (the constituents at the index weights) from the moment it was sent: an hour later, at the close, and one and five sessions on. Right means the composite rose after a consider, or did not rise after a stay flat or no new entries. SOXL's move is shown beside it for reference. Under {MIN_GRADED} graded calls is too few to mean anything."
            }
            match record {
                None => rsx! { p { class: "text-sm text-slate-500", "Loading…" } },
                Some(Err(_)) => rsx! { p { class: "text-sm text-red-800", "Could not load the record." } },
                Some(Ok(v)) if v.record.is_empty() => rsx! { p { class: "text-sm text-slate-500", "Nothing graded yet." } },
                Some(Ok(v)) => rsx! { RecordTable { rows: v.record } },
            }
        }
    }
}

#[component]
fn ScoresView(scores: DeskScores, now: i64) -> Element {
    let s = scores;
    let dir = s.direction.clone();
    rsx! {
        div { class: "mb-2 flex flex-wrap items-center gap-2",
            span { class: chip_class(action_tone(&s.stance)), "{action_label(&s.stance)}" }
            span { class: chip_class(risk_tone(&s.risk.level)), "risk {s.risk.level}" }
            span { class: "ml-auto text-xs text-slate-500", "{format_et_day_hm(s.as_of_ns, now)}" }
        }
        p { class: "mb-3 text-sm text-slate-800", "{s.why}" }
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
                div { class: "flex flex-wrap items-center gap-2",
                    span { class: chip_class(risk_tone(&o.risk_level)), "Risk {o.risk_level}" }
                    span { class: "text-sm font-semibold text-slate-900", "{o.headline}" }
                    span { class: "ml-auto text-xs text-slate-500", "{b.day}" }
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
                    span { class: chip_class(action_tone(&o.action)), "{action_label(&o.action)}" }
                    span { class: chip_class(risk_tone(&o.risk_level)), "Risk {o.risk_level}" }
                    span { class: "text-xs text-slate-500", "{o.horizon}" }
                }
                p { class: "mt-1 text-sm text-slate-800", "{o.thesis}" }
                if !o.invalidation.is_empty() {
                    p { class: "mt-1 text-xs text-slate-600", "Wrong if: " {o.invalidation.join("; ")} }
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
                span { class: chip_class(action_tone(&r.action)), "{action_label(&r.action)}" }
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

#[component]
fn RecordTable(rows: Vec<RecordRow>) -> Element {
    rsx! {
        div { class: "overflow-x-auto",
            table { class: "w-full text-sm",
                thead { class: "text-left text-xs uppercase tracking-wide text-slate-500",
                    tr {
                        th { class: "px-2 py-1", "Source" }
                        th { class: "px-2 py-1", "Recommendation" }
                        th { class: "px-2 py-1", "Horizon" }
                        th { class: "px-2 py-1 text-right", "Graded" }
                        th { class: "px-2 py-1 text-right", "Right" }
                        th { class: "px-2 py-1 text-right", "Index after, mean" }
                        th { class: "px-2 py-1 text-right text-slate-400", "SOXL after, mean" }
                    }
                }
                tbody { class: "divide-y divide-slate-100 font-mono",
                    for r in rows {
                        tr { key: "{r.source}-{r.action}-{r.horizon}",
                            td { class: "px-2 py-1 font-sans", "{source_label(&r.source)}" }
                            td { class: "px-2 py-1 font-sans", "{action_label(&r.action)}" }
                            td { class: "px-2 py-1", "{r.horizon}" }
                            td { class: "px-2 py-1 text-right", "{r.graded}" }
                            td { class: "px-2 py-1 text-right",
                                {match r.hit_rate_pct {
                                    Some(h) if r.graded < MIN_GRADED => format!("{h}% (too few)"),
                                    Some(h) => format!("{h}%"),
                                    None => "no call".into(),
                                }}
                            }
                            td { class: "px-2 py-1 text-right",
                                {r.mean_composite_return_pct.map(pct).unwrap_or_else(|| "—".into())}
                            }
                            td { class: "px-2 py-1 text-right text-slate-400",
                                {r.mean_return_pct.map(pct).unwrap_or_else(|| "—".into())}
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
