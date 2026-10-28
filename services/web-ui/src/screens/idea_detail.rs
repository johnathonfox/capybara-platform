//! One trade idea (PLAN B7): the committee's levels and reasoning, core-api's
//! own gate verdict, the data it was judged against, and what each agent run
//! cost.
//!
//! The rationale, key risks, invalidation and the committee transcript are
//! MODEL OUTPUT (the transcript's news step is derived from third-party
//! news). They render as text nodes only, never as HTML, and are labelled as
//! the agents' words. The verdict shown is always core-api's own gate;
//! agent-runner's advisory gate appears only to flag a disagreement.
//!
//! The market data (daily chart, indicators, latest trade, news) is what
//! idea-scout gathered for the agents, labelled with when; the news in it is
//! third-party text, rendered the same way. While the idea is still being
//! worked the page re-reads it, so the data and the committee's steps appear
//! as they land.
use dioxus::prelude::*;

use crate::api::{
    self, IdeaActionOutcome, IdeaContextView, IdeaDetail as Detail, IdeaMarketView, IdeaRunView,
};
use crate::app::Route;
use crate::components::chart::{candle_from_strings, volume_from_strings, DailyChart};
use crate::components::ui::Tone;
use crate::ideas;
use crate::ideas::{agents, market};

/// Re-read cadence while an idea is in progress. Each step of an analysis
/// takes seconds to minutes.
#[cfg(feature = "web")]
const WORKING_REFRESH_MS: u32 = 15_000;

#[component]
pub fn IdeaDetail(id: String) -> Element {
    let fetch_id = id.clone();
    let mut detail = use_resource(move || {
        let id = fetch_id.clone();
        async move { api::idea(id).await }
    });
    // Re-read only while the idea is being worked; a finished one stays put.
    #[cfg(feature = "web")]
    use_future(move || async move {
        loop {
            gloo_timers::future::TimeoutFuture::new(WORKING_REFRESH_MS).await;
            let working = matches!(
                &*detail.peek(),
                Some(Ok(d)) if ideas::Tab::InProgress.contains(&d.idea.effective_status)
            );
            if working {
                detail.restart();
            }
        }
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
            Fact { label: "Source", value: if i.origin == "adhoc" { format!("You ({})", i.requested_by.clone().unwrap_or_default()) } else { "Daily scan".into() } }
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

        match detail.context.clone() {
            Some(ctx) => rsx! {
                if let Some(m) = ctx.market.clone() {
                    MarketSection { market: m, gathered_at: ctx.gathered_at.clone() }
                }
                ContextSection { ctx }
            },
            None if ideas::Tab::InProgress.contains(&status) => rsx! {
                Section { title: "Market data the agents read",
                    p { class: "text-sm text-slate-500", "Gathering prices, indicators and news for {i.symbol}…" }
                }
            },
            None => rsx! {},
        }

        TranscriptSection { runs: detail.runs.clone() }

        if i.rank_facts.is_some() {
            RankSection { score: i.rank_score.clone(), facts: i.rank_facts.clone() }
        }

        TimelineSection {
            events: agents::timeline(&i.scan_date, &i.created_at, &i.loaded_at, &i.submitted_at, &i.decided_at)
        }

        IdeaOrders { id: i.id.clone() }

        RunsSection { runs: detail.runs.clone(), total: total_cost.to_string(), gate: i.gate.clone() }

        if can_dismiss {
            DismissButton { id: i.id.clone(), symbol: i.symbol.clone(), on_change }
        }
    }
}

/// What became of one attempt, in words: the broker's status once it has
/// reported the order, else what the submission record proves. Fixed copy;
/// the broker's reason is shown separately as a text node.
pub fn attempt_status(a: &api::IdeaOrderAttempt) -> (Tone, String) {
    if let Some(o) = &a.order {
        let status = contracts::ws::canonical_status(&o.status);
        return (
            crate::components::ui::order_status_tone(&status),
            crate::components::ui::humanize(&status),
        );
    }
    match a.submission_status.as_str() {
        "rejected" => (Tone::Bad, "Refused before reaching the broker".into()),
        "failed" => (Tone::Bad, "Not placed".into()),
        "pending" => (Tone::Warn, "Sending, not confirmed".into()),
        "submitted" => (
            Tone::Neutral,
            "Sent; the broker has not reported it yet".into(),
        ),
        other => (Tone::Warn, format!("Unknown ({other})")),
    }
}

/// The orders placed from this idea (gap #13), read from the submission
/// records so a refused or failed attempt still shows. Read-only.
#[component]
fn IdeaOrders(id: String) -> Element {
    let rid = id.clone();
    let res = use_resource(use_reactive!(|(rid,)| async move {
        let out = api::idea_orders(rid.clone()).await;
        (rid, out)
    }));
    let now = res()
        .filter(|(for_id, _)| *for_id == id)
        .map(|(_, r)| r.map_err(|_| ()));
    rsx! {
        IdeaOrdersList { attempts: now }
    }
}

#[component]
pub fn IdeaOrdersList(attempts: Option<Result<Vec<api::IdeaOrderAttempt>, ()>>) -> Element {
    rsx! {
        Section { title: "Orders from this idea".to_string(),
            p { class: "mb-2 text-xs text-slate-500",
                "Account orders placed from this idea, newest first. Exits and a bracket's broker-placed legs are not linked."
            }
            match attempts {
                None => rsx! { p { class: "text-sm text-slate-500", "Loading orders…" } },
                Some(Err(())) => rsx! {
                    p { class: "text-sm text-red-700", role: "alert", "Could not load orders for this idea." }
                },
                Some(Ok(list)) if list.is_empty() => rsx! {
                    p { class: "text-sm text-slate-500", "No order has been placed from this idea." }
                },
                Some(Ok(list)) => rsx! {
                    ul { class: "divide-y divide-slate-200 text-[13px]",
                        for a in list.iter() {
                            {
                                let (tone, status) = attempt_status(a);
                                let side = contracts::ws::canonical_side(&a.side);
                                rsx! {
                                    li { key: "{a.client_order_id}", class: "py-2",
                                        div { class: "flex flex-wrap items-center gap-2",
                                            span { class: "font-mono text-xs text-slate-500", "{crate::components::ui::format_et(a.ts_submitted_ns)}" }
                                            span { class: crate::components::ui::chip_class(crate::components::ui::side_tone(&side)), "{side}" }
                                            span { class: "font-mono font-semibold text-slate-900", "{a.instrument_id}" }
                                            if let Some(o) = &a.order {
                                                span { class: "font-mono text-slate-700", "qty {o.qty} · filled {o.filled_qty}" }
                                                if let Some(px) = &o.avg_fill_px {
                                                    span { class: "font-mono text-slate-700", "@ {px}" }
                                                }
                                            }
                                            span { class: crate::components::ui::chip_class(tone), "{status}" }
                                        }
                                        if let Some(o) = &a.order {
                                            if !o.reason.is_empty() {
                                                // A text node, never dangerous_inner_html.
                                                div { class: "mt-1 text-xs text-red-700", "{o.reason}" }
                                            }
                                        }
                                        for leg in a.protective_legs.iter() {
                                            div { key: "{leg.order_id}", class: "mt-1 ml-6 flex flex-wrap items-center gap-2 text-xs text-slate-600",
                                                span { "Protective stop" }
                                                span { class: "font-mono", "qty {leg.qty}" }
                                                span { class: crate::components::ui::chip_class(crate::components::ui::order_status_tone(&contracts::ws::canonical_status(&leg.status))),
                                                    "{crate::components::ui::humanize(&contracts::ws::canonical_status(&leg.status))}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                },
            }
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

/// One "Sources" chip: `(ok, text, title)`. A source's status is `"ok"` or
/// idea-scout's `SourceError` (`{vendor, kind, status, message}`,
/// `crates/context-sources`). It used to render as raw JSON, e.g. `profile:
/// {"kind":"not_found",...}` for SOXS, an ETF with no company profile. The
/// chip names the outcome and the vendor; the vendor's message goes in the
/// title.
pub fn source_chip(name: &str, status: &serde_json::Value) -> (bool, String, String) {
    if status.as_str() == Some("ok") {
        return (true, format!("{name}: ok"), format!("{name} was read."));
    }
    let field = |k: &str| status.get(k).and_then(|v| v.as_str());
    let vendor = field("vendor").unwrap_or("the vendor");
    let what = match field("kind") {
        Some("not_found") => "none",
        Some("refused") => "refused",
        Some("rate_limited") => "rate-limited",
        Some("upstream") => "unavailable",
        Some("malformed") => "unreadable",
        _ => "not read",
    };
    let why = match field("kind") {
        Some("not_found") => format!("{vendor} has nothing for this symbol (common for ETFs)."),
        Some("refused") => format!("{vendor} refused the request (key or plan)."),
        Some("rate_limited") => format!("{vendor} rate-limited the request."),
        Some("upstream") => format!("{vendor} could not be reached, or failed."),
        Some("malformed") => format!("{vendor} answered with data that was refused."),
        _ => "The status was not recognised.".to_string(),
    };
    let detail = field("message")
        .map(|m| format!(" {m}"))
        .unwrap_or_default();
    (
        false,
        format!("{name}: {what}"),
        format!("{name} was not used. {why}{detail}"),
    )
}

/// What idea-scout gathered for the agents, as of `gathered_at`: the daily
/// chart with the snapshot's session, the screener's indicators, the latest
/// trade and quote, and the news.
#[component]
fn MarketSection(market: IdeaMarketView, gathered_at: String) -> Element {
    let bars = market::bars(&market.daily_bars, &market.snapshot);
    let candles: Vec<_> = bars
        .iter()
        .filter_map(|b| {
            let ts = market::session_ts_ns(&b.session)?;
            candle_from_strings(ts, &b.open, &b.high, &b.low, &b.close)
        })
        .collect();
    let volumes: Vec<_> = bars
        .iter()
        .filter_map(|b| {
            let ts = market::session_ts_ns(&b.session)?;
            volume_from_strings(ts, &b.volume, &b.open, &b.close)
        })
        .collect();
    let span = match (bars.first(), bars.last()) {
        (Some(a), Some(z)) => format!("{} sessions, {} to {}", bars.len(), a.session, z.session),
        _ => "no sessions".to_string(),
    };
    let indicators = market::indicators(&market.signals);
    let latest = market::latest(&market.snapshot);
    let news = market::news(&market.news);
    let dash = || "—".to_string();
    let gathered = ideas::utc_minute(&gathered_at);

    rsx! {
        Section { title: "Market data the agents read",
            p { class: "mb-3 text-xs text-slate-500",
                "Gathered {gathered} for the committee. A record of what it read, not a live feed."
            }
            div { class: "mb-3 grid grid-cols-2 gap-2 text-sm sm:grid-cols-4",
                Fact { label: "Last trade", value: latest.last.clone().unwrap_or_else(dash) }
                Fact { label: "Traded at", value: latest.last_at.as_deref().map(ideas::utc_minute).unwrap_or_else(dash) }
                Fact { label: "Bid", value: latest.bid.clone().unwrap_or_else(dash) }
                Fact { label: "Ask", value: latest.ask.clone().unwrap_or_else(dash) }
            }

            p { class: "mb-1 text-xs font-medium text-slate-500", "Daily bars ({span}), volume below" }
            DailyChart { candles, volumes }

            p { class: "mt-4 mb-1 text-xs font-medium text-slate-500", "Technical indicators (from the daily bars)" }
            if indicators.is_empty() {
                p { class: "text-sm text-slate-500", "None: too little price history, or none were stored." }
            } else {
                div { class: "grid grid-cols-2 gap-2 sm:grid-cols-3 lg:grid-cols-5",
                    for ind in indicators.iter() {
                        div { key: "{ind.label}", class: "rounded border border-slate-200 bg-white p-2", title: "{ind.hint}",
                            div { class: "text-xs text-slate-500", "{ind.label}" }
                            div { class: "font-mono text-sm text-slate-900",
                                "{ind.value}"
                                if let Some(r) = ind.reading {
                                    span { class: "ml-2 rounded bg-slate-100 px-1.5 py-0.5 font-sans text-xs text-slate-600", "{r}" }
                                }
                            }
                        }
                    }
                }
            }

            p { class: "mt-4 mb-1 text-xs font-medium text-slate-500", "News" }
            if news.is_empty() {
                p { class: "text-sm text-slate-500", "No news was gathered." }
            } else {
                ul { class: "divide-y divide-slate-100",
                    for (n, item) in news.iter().enumerate() {
                        li { key: "{n}", class: "py-2",
                            match item.link.clone() {
                                Some(href) => rsx! {
                                    a {
                                        class: "text-sm font-medium text-slate-900 hover:underline",
                                        href: "{href}",
                                        target: "_blank",
                                        rel: "noopener noreferrer nofollow",
                                        "{item.headline}"
                                    }
                                },
                                None => rsx! { span { class: "text-sm font-medium text-slate-900", "{item.headline}" } },
                            }
                            div { class: "text-xs text-slate-500",
                                {item.publisher.clone().unwrap_or_else(|| "Unknown outlet".to_string())}
                                " · "
                                {item.published_at.as_deref().map(ideas::utc_minute).unwrap_or_else(|| "undated".to_string())}
                            }
                            if let Some(sm) = item.summary.clone() {
                                p { class: "mt-1 line-clamp-2 text-sm text-slate-600", "{sm}" }
                            }
                        }
                    }
                }
                p { class: "mt-2 text-xs text-slate-400",
                    "Headlines and summaries are the news vendor's words, as gathered. The agents read a paraphrase."
                }
            }
        }
    }
}

#[component]
fn ContextSection(ctx: IdeaContextView) -> Element {
    let sources: Vec<(bool, String, String)> = ctx
        .source_status
        .as_object()
        .map(|m| m.iter().map(|(k, v)| source_chip(k, v)).collect())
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
    let last = ideas::last_earnings(&ctx.last_earnings);
    rsx! {
        Section { title: "Data it was judged against",
            div { class: "grid grid-cols-2 gap-2 text-sm sm:grid-cols-4",
                Fact { label: "Session", value: ctx.as_of_session.clone() }
                Fact { label: "Gathered", value: ideas::utc_minute(&ctx.gathered_at) }
                Fact { label: "ATR(14)", value: ideas::money_cell(&ctx.atr14) }
                Fact { label: "Next earnings", value: earnings }
                Fact { label: "Shortable", value: shortable.to_string() }
                if let Some((head, _)) = last.as_ref() {
                    Fact { label: "Last earnings (already out)", value: head.clone() }
                }
            }
            if let Some((_, Some(detail))) = last.as_ref() {
                p { class: "mt-2 text-xs text-slate-500", title: "Surprise against the calendar's estimate; sentiment is the news vendor's label per article since the report.",
                    "{detail}"
                }
            }
            if !sources.is_empty() {
                p { class: "mt-3 text-xs font-medium text-slate-500", "Sources" }
                ul { class: "flex flex-wrap gap-2 text-xs",
                    for (ok, text, title) in sources.iter() {
                        li {
                            class: if *ok { "rounded bg-emerald-50 px-2 py-0.5 text-emerald-800" } else { "rounded bg-amber-50 px-2 py-0.5 text-amber-800" },
                            title: "{title}",
                            "{text}"
                        }
                    }
                }
            }
        }
    }
}

/// Every step the committee took for one run, in order. Defaults to the
/// newest run that has a transcript; earlier runs can be picked.
#[component]
fn TranscriptSection(runs: Vec<IdeaRunView>) -> Element {
    let with_transcript: Vec<(i64, String)> = runs
        .iter()
        .filter(|r| !agents::transcript(&r.transcript).is_empty())
        .map(|r| (r.run_id, ideas::utc_minute(&r.started_at)))
        .collect();
    let mut picked = use_signal(|| Option::<i64>::None);
    let Some(&(newest, _)) = with_transcript.first() else {
        return rsx! {};
    };
    let run_id = picked().unwrap_or(newest);
    let turns = runs
        .iter()
        .find(|r| r.run_id == run_id)
        .map(|r| agents::transcript(&r.transcript))
        .unwrap_or_default();
    rsx! {
        Section { title: "How the committee got there",
            p { class: "mb-3 text-xs text-slate-400",
                "Each step is the agent's own words, shown as written. Steps are checked for their numbers, not their judgement: the verdict above comes from core-api's checks, not from these."
            }
            if with_transcript.len() > 1 {
                div { class: "mb-3 flex flex-wrap items-center gap-2 text-xs",
                    span { class: "text-slate-500", "Run:" }
                    for (id, started) in with_transcript.iter().cloned() {
                        button {
                            r#type: "button",
                            key: "{id}",
                            class: if id == run_id { "rounded bg-slate-800 px-2 py-0.5 text-white" } else { "rounded border border-slate-300 px-2 py-0.5 text-slate-700 hover:bg-slate-50" },
                            onclick: move |_| picked.set(Some(id)),
                            "#{id} · {started}"
                        }
                    }
                }
            }
            ol { class: "space-y-2",
                for (n, t) in turns.iter().enumerate() {
                    TurnItem { key: "{run_id}-{n}", n: n + 1, turn: t.clone() }
                }
            }
        }
    }
}

#[component]
fn TurnItem(n: usize, turn: agents::Turn) -> Element {
    let (label, blurb) = agents::role_label(&turn.role);
    let is_news = turn.role == "guardrail_paraphrase";
    let meta = agents::turn_meta(&turn);
    let preview = agents::preview(&turn.output, 110);
    let body = agents::display_output(&turn.output);
    rsx! {
        li {
            details { class: if is_news { "group rounded border border-amber-200 bg-amber-50/50" } else { "group rounded border border-slate-200" },
                summary { class: "cursor-pointer list-none px-3 py-2",
                    div { class: "flex flex-wrap items-baseline gap-x-2",
                        span { class: "font-mono text-xs text-slate-400", "{n}." }
                        span { class: "text-sm font-medium text-slate-800", "{label}" }
                        span { class: "text-xs text-slate-400", "{meta}" }
                    }
                    if !preview.is_empty() {
                        div { class: "mt-0.5 truncate text-xs text-slate-500 group-open:hidden", "{preview}" }
                    }
                }
                div { class: "border-t border-slate-100 px-3 py-2",
                    if !blurb.is_empty() {
                        p { class: if is_news { "mb-2 text-xs font-medium text-amber-800" } else { "mb-2 text-xs text-slate-400" }, "{blurb}" }
                    }
                    pre { class: "whitespace-pre-wrap break-words font-sans text-sm text-slate-700", "{body}" }
                    if turn.cut_at_token_limit {
                        p { class: "mt-1 text-xs font-medium text-amber-800", "Stopped at its token limit: this answer may be cut short, and the roles after it were told so." }
                    }
                    if turn.truncated {
                        p { class: "mt-1 text-xs text-slate-400", "Cut at {agents::count(agents::STORED_CHARS as u64)} characters when it was stored." }
                    }
                }
            }
        }
    }
}

#[component]
fn RankSection(score: Option<String>, facts: Option<serde_json::Value>) -> Element {
    let rows = agents::rank_rows(&facts);
    rsx! {
        Section { title: "Why the scanner picked it",
            p { class: "mb-2 text-xs text-slate-400",
                "The daily scan ranks the whole market to decide which symbols the committee looks at. It is a shortlist, not a forecast: the previous system's backtest found these rankings had no predictive power."
            }
            if let Some(s) = score {
                p { class: "mb-2 text-sm text-slate-700", "Rank score " span { class: "font-mono", "{s}" } }
            }
            div { class: "grid grid-cols-2 gap-2 sm:grid-cols-4",
                for (label, value) in rows.iter() {
                    Fact { label: label.clone(), value: value.clone() }
                }
            }
        }
    }
}

#[component]
fn TimelineSection(events: Vec<(&'static str, String)>) -> Element {
    rsx! {
        Section { title: "Timeline",
            ol { class: "space-y-1 text-sm",
                for (what, when) in events.iter() {
                    li { class: "flex gap-3",
                        span { class: "w-44 shrink-0 font-mono text-xs text-slate-500", "{when}" }
                        span { class: "text-slate-700", "{what}" }
                    }
                }
            }
        }
    }
}

#[component]
fn RunsSection(runs: Vec<IdeaRunView>, total: String, gate: Option<serde_json::Value>) -> Element {
    // Only the newest run produced the gate on file, so only it is compared.
    let disagreement = runs
        .first()
        .and_then(|r| agents::gate_disagreement(&r.runner_gate, &gate));
    let tokens_total: i64 = runs
        .iter()
        .map(|r| r.tokens_in.unwrap_or(0) + r.tokens_out.unwrap_or(0))
        .sum();
    rsx! {
        Section { title: "Agent runs",
            if runs.is_empty() {
                p { class: "text-sm text-slate-500", "No runs yet." }
            } else {
                p { class: "mb-2 text-xs text-slate-500",
                    "Total LLM cost " span { class: "font-mono", "${total}" }
                    if tokens_total > 0 {
                        " · " span { class: "font-mono", "{agents::count(tokens_total as u64)}" } " tokens"
                    }
                }
                div { class: "overflow-x-auto",
                    table { class: "min-w-full text-left text-sm",
                        thead { class: "text-xs uppercase text-slate-500",
                            tr {
                                th { class: "py-1 pr-4", "Run" }
                                th { class: "py-1 pr-4", "Started" }
                                th { class: "py-1 pr-4", "Took" }
                                th { class: "py-1 pr-4", "Outcome" }
                                th { class: "py-1 pr-4", "Cost" }
                                th { class: "py-1 pr-4", "Tokens in / out" }
                                th { class: "py-1 pr-4", "Models" }
                                th { class: "py-1", "Note" }
                            }
                        }
                        tbody {
                            for r in runs.iter() {
                                tr { key: "{r.run_id}", class: "align-top",
                                    td { class: "py-1 pr-4 font-mono", "{r.run_id}" }
                                    td { class: "py-1 pr-4 text-xs", "{ideas::utc_minute(&r.started_at)}" }
                                    td { class: "py-1 pr-4 text-xs", "{agents::run_duration(&r.started_at, &r.finished_at).unwrap_or_else(|| \"—\".into())}" }
                                    td { class: "py-1 pr-4", "{r.outcome.clone().unwrap_or_else(|| \"running\".into())}" }
                                    td { class: "py-1 pr-4 font-mono", "${r.cost_usd}" }
                                    td { class: "py-1 pr-4 font-mono text-xs",
                                        match (r.tokens_in, r.tokens_out) {
                                            (Some(i), Some(o)) => format!("{} / {}", agents::count(i.max(0) as u64), agents::count(o.max(0) as u64)),
                                            _ => "—".to_string(),
                                        }
                                    }
                                    td { class: "py-1 pr-4 text-xs", "{agents::models(&r.models).join(\", \")}" }
                                    td { class: "py-1 text-xs text-slate-500", "{r.error.clone().unwrap_or_default()}" }
                                }
                            }
                        }
                    }
                }
                if let Some(d) = disagreement {
                    p { class: "mt-2 rounded bg-amber-50 p-2 text-xs text-amber-800", "{d}" }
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

#[cfg(test)]
mod tests {

    #[test]
    fn the_market_section_renders_the_data_and_links_only_safe_news() {
        use crate::testing::{count, render};
        let bar = |session: &str, close: &str| {
            serde_json::json!({"session": session, "open": "10.00", "high": "11.00",
                               "low": "9.50", "close": close, "volume": "1200"})
        };
        let market = IdeaMarketView {
            signals: serde_json::json!({"rsi_14": "72.4", "sma_cross": -1, "volume_breakout": true}),
            snapshot: serde_json::json!({
                "last_trade": {"price": "10.60", "at": "2026-10-22T19:59:58Z"},
                "quote": {"bid": "10.59", "ask": "10.61"},
                "daily": bar("2026-10-22", "10.60"),
            }),
            daily_bars: serde_json::json!([bar("2026-10-20", "10.20"), bar("2026-10-21", "10.40")]),
            news: serde_json::json!([
                {"headline": "Safe <b>story</b>", "url": "https://news.example/a", "publisher": "Benzinga",
                 "published_at": "2026-10-22T12:00:00Z", "summary": "A summary."},
                {"headline": "Script story", "url": "javascript:alert(1)", "published_at": "2026-10-21T12:00:00Z"},
            ]),
        };
        let html = render(
            MarketSection,
            MarketSectionProps {
                market,
                gathered_at: "2026-10-22T20:01:00Z".into(),
            },
        );
        assert!(html.contains("Gathered 2026-10-22 20:01 UTC"), "{html}");
        assert!(html.contains("not a live feed"));
        // Two daily bars and today's session from the snapshot.
        assert!(
            html.contains("3 sessions, 2026-10-20 to 2026-10-22"),
            "{html}"
        );
        assert!(html.contains("10.60") && html.contains("10.59") && html.contains("10.61"));
        assert!(html.contains("RSI (14)") && html.contains("overbought"));
        assert!(html.contains("death cross") && html.contains("Volume breakout"));
        // News: third-party text is escaped, and only the http(s) item links.
        assert!(html.contains("Safe &#60;b&#62;story&#60;/b&#62;"), "{html}");
        assert!(!html.contains("<b>"));
        // The chart draws in the browser only; a server render gets a placeholder.
        assert!(html.contains("Loading chart…"));
        assert_eq!(count(&html, "href=\"https://news.example/a\""), 1, "{html}");
        assert!(!html.contains("javascript:"), "{html}");
        assert!(html.contains("Script story"));
        assert!(html.contains("noopener noreferrer nofollow"));
    }

    #[test]
    fn source_chips_name_the_outcome_not_raw_json() {
        let (ok, text, _) = source_chip("news", &serde_json::json!("ok"));
        assert!(ok);
        assert_eq!(text, "news: ok");
        // Seen on the paper host 2026-10-09 for SOXS.
        let soxs = serde_json::json!({"kind":"not_found","message":"no profile for SOXS","status":null,"vendor":"finnhub"});
        let (ok, text, title) = source_chip("profile", &soxs);
        assert!(!ok);
        assert_eq!(text, "profile: none");
        assert!(!text.contains('{'));
        assert!(
            title.contains("finnhub has nothing for this symbol"),
            "{title}"
        );
        assert!(title.ends_with("no profile for SOXS"), "{title}");
        let (_, text, _) =
            source_chip("x", &serde_json::json!({"kind":"upstream","vendor":"fred"}));
        assert_eq!(text, "x: unavailable");
        let (_, text, title) = source_chip("x", &serde_json::json!(42));
        assert_eq!(text, "x: not read");
        assert!(title.contains("not recognised"));
    }

    use super::*;
    use crate::testing::render;
    use serde_json::json;

    fn attempt(status: &str, order: Option<(&str, &str)>, legs: &[&str]) -> api::IdeaOrderAttempt {
        let view = |id: &str, st: &str, reason: &str| api::OrderView {
            order_id: id.into(),
            broker_order_id: "b".into(),
            instrument_id: "NVDA.US".into(),
            side: "BUY".into(),
            status: st.into(),
            origin: "MANUAL".into(),
            qty: "2".into(),
            filled_qty: "0".into(),
            avg_fill_px: None,
            limit_px: Some("100".into()),
            reason: reason.into(),
            ts_ns: 1,
            strategy_id: None,
            strategy_version: None,
            idea_id: None,
        };
        api::IdeaOrderAttempt {
            client_order_id: format!("capy-{status}"),
            submission_status: status.into(),
            ts_submitted_ns: 1,
            side: "BUY".into(),
            instrument_id: "NVDA.US".into(),
            order: order.map(|(st, reason)| view("capy-x", st, reason)),
            protective_legs: legs.iter().map(|l| view(l, "NEW", "")).collect(),
        }
    }

    #[test]
    fn every_attempt_says_what_became_of_it() {
        assert_eq!(
            attempt_status(&attempt("rejected", None, &[])).1,
            "Refused before reaching the broker"
        );
        assert_eq!(
            attempt_status(&attempt("failed", None, &[])).1,
            "Not placed"
        );
        assert_eq!(
            attempt_status(&attempt("pending", None, &[])).1,
            "Sending, not confirmed"
        );
        assert_eq!(
            attempt_status(&attempt("submitted", None, &[])).1,
            "Sent; the broker has not reported it yet"
        );
        // Once the broker reported it, its status wins.
        assert_eq!(
            attempt_status(&attempt("submitted", Some(("FILLED", "")), &[])).1,
            "Filled"
        );
    }

    #[test]
    fn the_orders_list_nests_legs_and_escapes_the_reason() {
        let html = render(
            IdeaOrdersList,
            IdeaOrdersListProps {
                attempts: Some(Ok(vec![
                    attempt(
                        "submitted",
                        Some(("CANCELED", "<b>x</b>")),
                        &["capy-x-prot-0"],
                    ),
                    attempt("rejected", None, &[]),
                ])),
            },
        );
        assert!(html.contains("Protective stop"), "{html}");
        assert!(
            html.contains("Refused before reaching the broker"),
            "{html}"
        );
        assert!(
            !html.contains("<b>x</b>"),
            "the broker reason is a text node: {html}"
        );
        let empty = render(
            IdeaOrdersList,
            IdeaOrdersListProps {
                attempts: Some(Ok(vec![])),
            },
        );
        assert!(
            empty.contains("No order has been placed from this idea."),
            "{empty}"
        );
        let failed = render(
            IdeaOrdersList,
            IdeaOrdersListProps {
                attempts: Some(Err(())),
            },
        );
        assert!(
            failed.contains("Could not load orders for this idea."),
            "{failed}"
        );
    }

    fn run(id: i64, transcript: serde_json::Value, runner_verdict: &str) -> IdeaRunView {
        IdeaRunView {
            run_id: id,
            started_at: "2026-10-02T21:01:00.5Z".into(),
            finished_at: Some("2026-10-02T21:02:30.5Z".into()),
            outcome: Some("analyzed".into()),
            cost_usd: "0.42".into(),
            tokens_in: Some(51_234),
            tokens_out: Some(6_120),
            models: Some(json!(["claude-x", "deepseek-y"])),
            transcript: Some(transcript),
            runner_gate: Some(json!({ "verdict": runner_verdict })),
            error: None,
        }
    }

    fn turns() -> serde_json::Value {
        json!([
            {"role": "guardrail_paraphrase", "tier": "cheap", "output": "Earnings beat, guidance raised."},
            {"role": "idea_bull", "tier": "frontier", "output": "<script>alert(1)</script> Strong trend.",
             "model": "claude-x", "tokens_in": 4000, "tokens_out": 500, "elapsed_ms": 8123},
            {"role": "idea_risk_manager", "tier": "frontier", "output": "{\"verdict\":\"approve\"}"}
        ])
    }

    #[derive(Props, Clone, PartialEq)]
    struct RunsOnly {
        runs: Vec<IdeaRunView>,
    }

    fn transcript_host(p: RunsOnly) -> Element {
        rsx! { TranscriptSection { runs: p.runs } }
    }

    #[test]
    fn the_transcript_renders_every_step_as_escaped_text() {
        let html = render(
            transcript_host,
            RunsOnly {
                runs: vec![run(9, turns(), "Pass"), run(8, turns(), "Pass")],
            },
        );
        for label in [
            "News summary",
            "Bull",
            "Risk manager",
            "How the committee got there",
        ] {
            assert!(html.contains(label), "missing {label}");
        }
        assert!(
            html.contains("Data, not instructions"),
            "the news step is labelled"
        );
        assert!(
            !html.contains("<script>"),
            "model output must never become markup"
        );
        assert!(html.contains("&#60;script&#62;"));
        assert!(html.contains("claude-x · 4,000 in / 500 out · 8.1 s"));
        assert!(
            html.contains("Verdict: approve"),
            "JSON answers read as labelled lines"
        );
        assert!(
            html.contains("#9") && html.contains("#8"),
            "a run picker when several runs have transcripts"
        );
    }

    #[test]
    fn no_transcript_renders_nothing() {
        let html = render(
            transcript_host,
            RunsOnly {
                runs: vec![run(1, json!([]), "Pass")],
            },
        );
        assert!(!html.contains("How the committee got there"));
    }

    #[derive(Props, Clone, PartialEq)]
    struct RunsHost {
        runs: Vec<IdeaRunView>,
        gate: Option<serde_json::Value>,
    }

    fn runs_host(p: RunsHost) -> Element {
        rsx! { RunsSection { runs: p.runs, total: "0.42".to_string(), gate: p.gate } }
    }

    #[test]
    fn runs_show_usage_and_flag_a_gate_disagreement() {
        let html = render(
            runs_host,
            RunsHost {
                runs: vec![run(9, turns(), "Pass")],
                gate: Some(json!({"verdict": "Fail"})),
            },
        );
        assert!(html.contains("51,234 / 6,120"));
        assert!(html.contains("claude-x, deepseek-y"));
        assert!(html.contains("1 min 30 s"));
        assert!(html.contains("is the one that counts"), "{html}");
        let agree = render(
            runs_host,
            RunsHost {
                runs: vec![run(9, turns(), "Fail")],
                gate: Some(json!({"verdict": "Fail"})),
            },
        );
        assert!(!agree.contains("is the one that counts"));
    }

    #[derive(Props, Clone, PartialEq)]
    struct RankHost {
        facts: Option<serde_json::Value>,
    }

    fn rank_host(p: RankHost) -> Element {
        rsx! { RankSection { score: Some("0.81".to_string()), facts: p.facts } }
    }

    #[test]
    fn the_ranking_carries_its_no_forecast_caveat() {
        let html = render(
            rank_host,
            RankHost {
                facts: Some(
                    json!({"composite": "0.81", "change_pct": "3.2", "signals": {"rsi_14": "61"}}),
                ),
            },
        );
        assert!(html.contains("not a forecast"));
        assert!(html.contains("RSI(14)") && html.contains("3.2%"));
    }

    #[test]
    fn a_swing_ranking_names_its_funnel_and_setup_under_the_same_caveat() {
        let html = render(
            rank_host,
            RankHost {
                facts: Some(json!({
                    "funnel": "swing_v1", "legacy_composite": "0.42", "price": "48.2",
                    "setup": {"name": "base_breakdown", "direction": "short", "level": "47.9"}
                })),
            },
        );
        assert!(html.contains("not a forecast"), "{html}");
        assert!(
            html.contains("Funnel") && html.contains("swing_v1"),
            "{html}"
        );
        assert!(
            html.contains("Setup") && html.contains("Base breakdown · short"),
            "{html}"
        );
        assert!(html.contains("Legacy composite"), "{html}");
        let funnel = html.find("swing_v1").unwrap();
        assert!(funnel < html.find("Base breakdown").unwrap());
        assert!(html.find("Base breakdown").unwrap() < html.find("Legacy composite").unwrap());
    }
}
