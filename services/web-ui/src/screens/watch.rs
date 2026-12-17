//! `/watch` (DECISIONS 44): the index watch's dashboard. News, trends and
//! events for the SOXL desk's underlying stocks, with SOXL beside them.
//! Read-only: nothing here changes the account, an order or a setting.
//!
//! Every figure is the decimal the watch computed and core-api stored;
//! parsing to f64 happens only to place a sparkline pixel or pick a colour,
//! never for a number anyone reads. "Loading", "could not load" and "the
//! watch has never run here" are different states and look different.

use dioxus::prelude::*;
use rust_decimal::Decimal;

use contracts::watch::{BoardRow, WatchEvent, WatchNews};

use crate::api::{WatchBoardView, WatchBudgetView};
use crate::app::Route;
use crate::components::chart::TrendChart;
use crate::components::idea_status::ago;
use crate::components::ui::{chip_class, format_et_day_hm, now_ns, use_tick, Tone};
use crate::screens::net_worth::chart_points;

/// Rows in board order: the index composite, then the fund and the inverse
/// fund (flows only), the market markers (QQQ, SMH), then the constituents
/// worst day first (a name with no change yet
/// last), ties by symbol.
pub fn sort_rows(rows: &[BoardRow]) -> Vec<BoardRow> {
    let mut v = rows.to_vec();
    v.sort_by(|a, b| {
        let rank = |r: &BoardRow| match r.role.as_str() {
            "composite" => 0,
            "fund" => 1,
            "inverse" => 2,
            "market" => 3,
            _ => 4,
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| match (a.change_pct, b.change_pct) {
                (Some(x), Some(y)) => x.cmp(&y),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            })
            .then_with(|| a.symbol.cmp(&b.symbol))
    });
    v
}

/// The constituents' breadth: (up, down, flat or unknown, median day %).
pub fn breadth(rows: &[BoardRow]) -> (usize, usize, usize, Option<Decimal>) {
    let mut changes: Vec<Decimal> = Vec::new();
    let (mut up, mut down, mut other) = (0, 0, 0);
    for r in rows.iter().filter(|r| r.role == "constituent") {
        match r.change_pct {
            Some(c) if c > Decimal::ZERO => {
                up += 1;
                changes.push(c)
            }
            Some(c) if c < Decimal::ZERO => {
                down += 1;
                changes.push(c)
            }
            Some(c) => {
                other += 1;
                changes.push(c)
            }
            None => other += 1,
        }
    }
    changes.sort();
    let median = match changes.len() {
        0 => None,
        n if n % 2 == 1 => Some(changes[n / 2]),
        n => Some(((changes[n / 2 - 1] + changes[n / 2]) / Decimal::TWO).round_dp(2)),
    };
    (up, down, other, median)
}

/// A price to the cent, as a board shows it: `80.4721` reads `80.47`.
pub fn price(d: Decimal) -> String {
    d.round_dp(2).to_string()
}

/// `+1.25%` / `−0.40%`, or an em dash.
pub fn pct(d: Option<Decimal>) -> String {
    match d {
        None => "—".into(),
        Some(d) if d.is_sign_negative() && !d.is_zero() => format!("−{}%", d.abs()),
        Some(d) => format!("+{d}%"),
    }
}

/// The text colour for a signed figure.
pub fn sign_class(d: Option<Decimal>) -> &'static str {
    match d {
        Some(d) if d > Decimal::ZERO => "text-up",
        Some(d) if d < Decimal::ZERO => "text-down",
        _ => "text-slate-500",
    }
}

/// A move in the window worth a second look: at least one ATR either way.
pub fn move_class(d: Option<Decimal>) -> &'static str {
    match d {
        Some(d) if d <= Decimal::NEGATIVE_ONE => "font-semibold text-down",
        Some(d) if d >= Decimal::ONE => "font-semibold text-up",
        _ => "text-slate-600",
    }
}

pub fn severity_tone(s: &str) -> Tone {
    match s {
        "page" => Tone::Alarm,
        "warn" => Tone::Warn,
        _ => Tone::Info,
    }
}

pub fn sentiment_tone(s: &str) -> Tone {
    match s {
        "negative" => Tone::Down,
        "positive" => Tone::Up,
        _ => Tone::Neutral,
    }
}

pub fn impact_tone(s: &str) -> Tone {
    match s {
        "major" => Tone::Bad,
        "minor" => Tone::Warn,
        _ => Tone::Neutral,
    }
}

/// The watch's own state, in words, and how worried to look.
pub fn watch_status(v: &WatchBoardView, now: i64) -> (Tone, String) {
    let Some(hb) = v.heartbeat.as_ref() else {
        return (
            Tone::Neutral,
            "The index watch has not run on this host (INDEX_WATCH_ENABLED is off).".into(),
        );
    };
    let age_s = (now - hb.last_tick_ns) / 1_000_000_000;
    let phase = v
        .board
        .as_ref()
        .and_then(|b| b.session_phase.clone())
        .unwrap_or_else(|| "unknown".into())
        .replace('_', " ");
    let mut text = format!(
        "Last tick {} ago · session {phase}",
        ago(now, hb.last_tick_ns)
    );
    if let Some(n) = hb.last_news_poll_ns {
        text.push_str(&format!(" · news polled {} ago", ago(now, n)));
    }
    if let Some(e) = &hb.last_error {
        text.push_str(&format!(" · last tick failed at: {e}"));
    }
    // The broker's calendar unread: session hours unconfirmed. Said here,
    // once, not in the brief's prose (operator review 2026-12-16).
    let no_calendar = v.board.as_ref().is_some_and(|b| b.market.is_none());
    if no_calendar {
        text.push_str(" · calendar unread: session hours unconfirmed");
    }
    let tone = if age_s > 600 {
        Tone::Bad
    } else if hb.last_error.is_some() || no_calendar {
        Tone::Warn
    } else {
        Tone::Good
    };
    (tone, text)
}

pub fn budget_line(b: &WatchBudgetView) -> String {
    if !b.triage_enabled {
        return "News triage is off on this host: news is shown, never labelled or sent.".into();
    }
    format!(
        "Triage today: ${} of ${} · {} waiting",
        b.budget.spent_usd.round_dp(4),
        b.budget.cap_usd,
        b.budget.pending
    )
}

fn spark(closes: &[Decimal]) -> String {
    let s: Vec<String> = closes.iter().map(|c| c.to_string()).collect();
    let refs: Vec<&str> = s.iter().map(String::as_str).collect();
    chart_points(&refs, 80.0, 20.0)
}

/// Events and news items listed before "show all".
pub const LIST_SHOWN: usize = 10;
/// This many events of one kind close together read as one row.
pub const GROUP_MIN: usize = 3;
/// How far apart in time two events of one kind may be and still group.
const GROUP_SPAN_NS: i64 = 10 * 60 * 1_000_000_000;
/// The overnight session's gaps arrive one by one over hours, not at the
/// open's minute: one session of them reads as one row (operator review
/// 2026-12-16: eight separate GAP UP … OVERNIGHT warnings).
const OVERNIGHT_SPAN_NS: i64 = 12 * 60 * 60 * 1_000_000_000;

fn group_span(pattern: &str) -> i64 {
    if pattern.ends_with("OVERNIGHT") {
        OVERNIGHT_SPAN_NS
    } else {
        GROUP_SPAN_NS
    }
}

/// The page's sections, in order, for the jump bar: (element id, label).
pub const SECTIONS: [(&str, &str); 8] = [
    ("board", "Board"),
    ("charts", "Charts"),
    ("desk", "Desk read"),
    ("brief", "Brief"),
    ("record", "Track record"),
    ("prints", "Prints"),
    ("events", "Events"),
    ("news", "News"),
];

/// An event's title with its symbol taken out and each figure an
/// ellipsis: `CBRS GAP DOWN 10.8% AT THE OPEN` reads
/// `GAP DOWN … AT THE OPEN`, `SOXL VOLUME 3.2X ITS PACE` reads
/// `VOLUME … ITS PACE`.
pub fn event_pattern(e: &WatchEvent) -> String {
    let t = e.title.strip_prefix(e.symbol.as_str()).unwrap_or(&e.title);
    let mut out: Vec<&str> = Vec::new();
    for w in t.split_whitespace() {
        let w = if w.chars().any(|c| c.is_ascii_digit()) {
            "…"
        } else {
            w
        };
        if !(w == "…" && out.last() == Some(&"…")) {
            out.push(w);
        }
    }
    out.join(" ")
}

/// A group's headline: how many names, and how many events when a name
/// has more than one (a gap that widened pages again).
pub fn group_label(events: &[WatchEvent], pattern: &str) -> String {
    let mut names: Vec<&str> = events.iter().map(|e| e.symbol.as_str()).collect();
    names.sort();
    names.dedup();
    if names.len() == events.len() {
        format!("{} names: {pattern}", names.len())
    } else {
        format!("{} names, {} events: {pattern}", names.len(), events.len())
    }
}

/// One row of the events list: an event, or several of one kind and
/// severity within ten minutes of each other (the open's gap pages).
#[derive(Debug, Clone, PartialEq)]
pub enum EventItem {
    One(WatchEvent),
    Group {
        severity: String,
        pattern: String,
        events: Vec<WatchEvent>,
    },
}

pub fn group_events(events: &[WatchEvent]) -> Vec<EventItem> {
    // (severity, pattern, earliest, latest, members), in first-seen order.
    let mut clusters: Vec<(String, String, i64, i64, Vec<WatchEvent>)> = Vec::new();
    for e in events {
        let pat = event_pattern(e);
        let t = e.observed_at_ns;
        let span = group_span(&pat);
        let found = clusters
            .iter_mut()
            .find(|c| c.0 == e.severity && c.1 == pat && t >= c.2 - span && t <= c.3 + span);
        match found {
            Some(c) => {
                c.2 = c.2.min(t);
                c.3 = c.3.max(t);
                c.4.push(e.clone());
            }
            None => clusters.push((e.severity.clone(), pat, t, t, vec![e.clone()])),
        }
    }
    let mut out = Vec::new();
    for (severity, pattern, _, _, members) in clusters {
        if members.len() >= GROUP_MIN && !pattern.is_empty() {
            out.push(EventItem::Group {
                severity,
                pattern,
                events: members,
            });
        } else {
            out.extend(members.into_iter().map(EventItem::One));
        }
    }
    out
}

/// The symbols a viewer can filter the events and news to: the index's
/// stocks, A to Z.
pub fn filter_symbols(v: &WatchBoardView) -> Vec<String> {
    let mut s: Vec<String> = v
        .board
        .as_ref()
        .map(|b| {
            b.rows
                .iter()
                .filter(|r| r.role == "constituent")
                .map(|r| r.symbol.clone())
                .collect()
        })
        .unwrap_or_default();
    s.sort();
    s
}

fn jump_to(id: &'static str) {
    dioxus::document::eval(&format!(
        "document.getElementById('{id}')?.scrollIntoView({{behavior: 'smooth', block: 'start'}})"
    ));
}

#[component]
pub fn Watch() -> Element {
    let mut selected = use_signal(|| None::<String>);
    // The board's move column: 5, 15 or the move window's minutes; 0 is
    // the move window (its length comes with the board).
    let move_win = use_signal(|| 0_i64);
    let mut board = use_resource(crate::api::watch_board);
    let mut budget = use_resource(crate::api::watch_budget);
    let mut events = use_resource(move || crate::api::watch_events(selected()));
    let mut news = use_resource(move || crate::api::watch_news(selected()));
    let mut scores = use_resource(crate::api::watch_scores);
    let mut recs = use_resource(crate::api::watch_recommendations);
    let mut record = use_resource(crate::api::watch_record);
    let mut sweeps = use_resource(crate::api::watch_sweeps);
    let mut morning = use_resource(crate::api::watch_morning);
    let mut flows = use_resource(crate::api::watch_flows);
    // Daily figures (Finnhub's basic financials): read once with the page.
    let fundamentals = use_resource(crate::api::watch_fundamentals);
    let mut earnings = use_resource(crate::api::watch_earnings);
    let all_events = use_signal(|| false);
    let all_news = use_signal(|| false);
    let tick = use_tick(30_000);
    let mut first = use_signal(|| true);
    use_effect(move || {
        let _ = tick();
        if *first.peek() {
            first.set(false);
            return;
        }
        board.restart();
        budget.restart();
        events.restart();
        news.restart();
        scores.restart();
        recs.restart();
        record.restart();
        sweeps.restart();
        morning.restart();
        flows.restart();
        earnings.restart();
    });
    let now = now_ns();
    let board_view = match board() {
        Some(Ok(v)) => Some(v),
        _ => None,
    };
    let freshness = match board() {
        None => (Tone::Neutral, "Loading…".to_string()),
        Some(Err(_)) => (Tone::Bad, "Board: could not load".to_string()),
        Some(Ok(v)) => watch_status(&v, now),
    };
    let symbols = board_view.as_ref().map(filter_symbols).unwrap_or_default();

    rsx! {
        div { class: "min-w-0",
            div { class: "mx-auto max-w-7xl px-6 pb-6",
                h1 { class: "mt-6 mb-1 text-2xl font-bold tracking-tight text-slate-900", "Index watch" }
                details { class: "mb-3 text-sm text-slate-600",
                    summary { class: "cursor-pointer text-slate-500", "The SOXL desk's underlying stocks, watched around the clock. Nothing here trades or changes an order." }
                    p { class: "mt-1",
                        "The desk itself is paused. Sent to Telegram: falls, gaps up and down, earnings results, news triaged negative or major, and a frontier model's take after each page. Recommendations are unvalidated and graded in the track record. Click a stock's name for its own page: its news, events and earnings."
                    }
                }
                if let Some(b) = board_view.as_ref().and_then(|v| v.board.clone()) {
                    SoxlHero { board: b, now }
                }
                // The answer first: the desk's stance, risk and direction sit
                // straight under the price, above the section tabs (operator
                // review 2026-12-16).
                crate::screens::watch_desk::StatusStrip { scores: scores(), now }
                nav { class: "sticky top-0 z-20 -mx-6 mb-4 flex flex-wrap items-center gap-x-1 gap-y-1 border-b border-slate-200 bg-slate-50 px-6 py-2",
                    "aria-label": "Sections",
                    for (id, label) in SECTIONS {
                        button {
                            key: "{id}",
                            r#type: "button",
                            class: "rounded px-2 py-0.5 text-xs font-medium text-slate-600 hover:bg-slate-200 hover:text-slate-900",
                            onclick: move |_| jump_to(id),
                            "{label}"
                        }
                    }
                    span { class: "ml-auto {chip_class(freshness.0)}", "{freshness.1}" }
                }
                section { id: "board", class: "mb-6 scroll-mt-16",
                    match board() {
                        None => rsx! { p { class: "text-sm text-slate-500", "Loading the board…" } },
                        Some(Err(_)) => rsx! {
                            p { class: "rounded-lg border border-red-200 bg-red-50 p-3 text-sm text-red-800",
                                "Could not load the board from core-api. This is unknown, not all clear."
                            }
                        },
                        Some(Ok(v)) => rsx! {
                            BoardSection {
                                view: v.clone(),
                                now,
                                selected,
                                move_win,
                                fwd: match fundamentals() {
                                    Some(Ok(f)) => forward_map(&f.rows),
                                    _ => Forward::new(),
                                },
                            }
                        },
                    }
                    match budget() {
                        Some(Ok(b)) => rsx! { p { class: "mt-2 text-xs text-slate-500", "{budget_line(&b)}" } },
                        Some(Err(_)) => rsx! { p { class: "mt-2 text-xs text-amber-800", "Triage budget: could not load." } },
                        None => rsx! {},
                    }
                }
                div { id: "charts", class: "scroll-mt-16",
                    crate::screens::watch_price::PriceCharts {}
                }
                crate::screens::watch_desk::DeskSection {
                    scores: scores(),
                    recs: recs(),
                    sweeps: sweeps(),
                    flows: flows(),
                    earnings: earnings(),
                    now,
                }
                crate::screens::watch_desk::BriefSection { morning: morning(), now }
                crate::screens::watch_desk::RecordSection { record: record() }
                div { id: "prints", class: "scroll-mt-16",
                    crate::screens::watch_prints::PrintsPanel {
                        weights: board_view.as_ref().and_then(|v| v.board.as_ref().map(|b| b.weights.clone())).unwrap_or_default(),
                    }
                }
                div { class: "mt-4 flex flex-wrap items-center gap-2 text-sm",
                    label { class: "text-slate-600", r#for: "watch-filter", "Events and news for" }
                    select {
                        id: "watch-filter",
                        class: "rounded border border-slate-300 bg-white px-2 py-0.5 text-sm text-slate-800",
                        value: selected().unwrap_or_default(),
                        onchange: move |e| {
                            let v = e.value();
                            selected.set(if v.is_empty() { None } else { Some(v) });
                        },
                        option { value: "", "every name" }
                        for sym in symbols.iter() {
                            option { key: "{sym}", value: "{sym}", "{sym}" }
                        }
                    }
                    if selected().is_some() {
                        button {
                            class: "rounded border border-slate-300 px-2 py-0.5 text-xs text-slate-700 hover:bg-slate-100",
                            onclick: move |_| selected.set(None),
                            "Show all names"
                        }
                    }
                }
                div { class: "mt-4 grid gap-4 lg:grid-cols-2",
                    section { id: "events", class: "scroll-mt-16 rounded-xl border border-slate-200 bg-white p-4",
                        h2 { class: "mb-2 text-sm font-semibold text-slate-800", "Events" }
                        match events() {
                            None => rsx! { p { class: "text-sm text-slate-500", "Loading…" } },
                            Some(Err(_)) => rsx! { p { class: "text-sm text-red-800", "Could not load events." } },
                            Some(Ok(v)) if v.events.is_empty() => rsx! {
                                p { class: "text-sm text-slate-500", "No events yet." }
                            },
                            Some(Ok(v)) => {
                                let items = group_events(&v.events);
                                let total = items.len();
                                let shown = if all_events() { total } else { total.min(LIST_SHOWN) };
                                rsx! {
                                    ul { class: "divide-y divide-slate-100",
                                        for (i, item) in items.into_iter().take(shown).enumerate() {
                                            match item {
                                                EventItem::One(e) => rsx! { EventRow { key: "e{e.id}", event: e, now } },
                                                EventItem::Group { severity, pattern, events } => rsx! {
                                                    EventGroup { key: "g{i}", severity, pattern, events, now }
                                                },
                                            }
                                        }
                                    }
                                    if total > LIST_SHOWN {
                                        crate::screens::watch_desk::ShowMore { all: all_events, total, shown: LIST_SHOWN }
                                    }
                                }
                            }
                        }
                    }
                    section { id: "news", class: "scroll-mt-16 rounded-xl border border-slate-200 bg-white p-4",
                        h2 { class: "mb-2 text-sm font-semibold text-slate-800", "News" }
                        match news() {
                            None => rsx! { p { class: "text-sm text-slate-500", "Loading…" } },
                            Some(Err(_)) => rsx! { p { class: "text-sm text-red-800", "Could not load news." } },
                            Some(Ok(v)) if v.items.is_empty() => rsx! {
                                p { class: "text-sm text-slate-500", "No news yet." }
                            },
                            Some(Ok(v)) => {
                                let total = v.items.len();
                                let shown = if all_news() { total } else { total.min(LIST_SHOWN) };
                                rsx! {
                                    ul { class: "divide-y divide-slate-100",
                                        for n in v.items.iter().take(shown).cloned() {
                                            NewsRow { key: "{n.id}", item: n, now }
                                        }
                                    }
                                    if total > LIST_SHOWN {
                                        crate::screens::watch_desk::ShowMore { all: all_news, total, shown: LIST_SHOWN }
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
fn BoardSection(
    view: WatchBoardView,
    now: i64,
    selected: Signal<Option<String>>,
    move_win: Signal<i64>,
    fwd: Forward,
) -> Element {
    let Some(board) = view.board.clone() else {
        let (tone, status) = watch_status(&view, now);
        return rsx! { p { class: chip_class(tone), "{status}" } };
    };
    let (index_rows, outside) = split_rows(&board.rows);
    let (up, down, other, median) = breadth(&board.rows);
    let mins = board.move_window_mins;
    let since = if since_last_close(&board) {
        "since the last close"
    } else {
        "on the day"
    };
    rsx! {
        p { class: "mb-2 text-sm text-slate-700",
            "Constituents: "
            span { class: "text-up font-semibold", "{up} up" }
            ", "
            span { class: "text-down font-semibold", "{down} down" }
            if other > 0 { ", {other} flat or no trade yet" }
            " · median "
            span { class: sign_class(median), "{pct(median)}" }
            " {since}"
        }
        BoardTable { rows: index_rows, mins, now, selected, move_win, fwd: fwd.clone() }
        if !outside.is_empty() {
            div { class: "mt-4 mb-1 flex items-center gap-2",
                h3 { class: "text-sm font-semibold text-slate-800", "Outside the index" }
                crate::components::ui::DisplayOnly { why: "Not in the composite, the breadth or the scores (DECISIONS 45).".to_string() }
            }
            p { class: "mb-2 text-xs text-slate-500",
                "The funds and the market markers. The funds are read as flows (volume and short sales), never their price."
            }
            BoardTable { rows: outside, mins, now, selected, move_win, fwd: fwd.clone() }
        }
    }
}

/// The index's rows (the composite, then the stocks, worst day first) and
/// the rest (the fund, the inverse fund, the market markers), each in board
/// order.
pub fn split_rows(rows: &[BoardRow]) -> (Vec<BoardRow>, Vec<BoardRow>) {
    sort_rows(rows)
        .into_iter()
        .partition(|r| r.role == "composite" || r.role == "constituent")
}

/// Whether the board's change is a move since the last regular close
/// rather than a session's: the market closed and today's session not
/// begun (a weekend or a holiday, or before 04:00 ET). The same test as
/// core-api's snapshot for the sweep.
pub fn since_last_close(board: &contracts::watch::WatchBoard) -> bool {
    if board.session_phase.as_deref() != Some("closed") {
        return false;
    }
    let Some(m) = board.market.as_ref() else {
        return false;
    };
    let Some(day) = m.today_session.as_ref() else {
        return true;
    };
    let (h, mi) = crate::components::ui::et_hour_minute(board.as_of_ns);
    day.date == m.today && format!("{h:02}:{mi:02}") < day.open
}

/// SOXL's price at the top of the page, for the operator's eyes: what the
/// board's fund row reads (its price is never scored, graded or
/// recommended from, DECISIONS 45).
#[component]
pub fn SoxlHero(board: contracts::watch::WatchBoard, now: i64) -> Element {
    // Before the early return: a hook's place must not depend on the data.
    let mut range = use_signal(|| TREND_RANGES[0].1);
    let mut width = use_signal(|| crate::screens::watch_price::DAY_DEFAULT_WIDTH);
    let Some(r) = board.rows.iter().find(|r| r.role == "fund").cloned() else {
        return rsx! {};
    };
    // The baseline named, so it reads beside the price panel's "vs prior
    // close" (operator review 2026-12-16).
    let since = match r.prev_close {
        Some(p) => format!("since the {} close", price(p)),
        None if since_last_close(&board) => "since the last close".to_string(),
        None => "today".to_string(),
    };
    let view = trend_view(&board.trend, range());
    let avg = |v: Option<Decimal>| v.map(price).unwrap_or_else(|| "—".into());
    rsx! {
        div { class: "mb-4 rounded-xl border border-slate-200 bg-white px-5 py-4",
        div { class: "flex flex-wrap items-end gap-x-6 gap-y-1",
            div {
                div { class: "text-xs font-semibold uppercase tracking-wide text-slate-500", "{r.symbol}" }
                div { class: "font-mono text-4xl font-bold text-slate-900",
                    {r.last.map(price).unwrap_or_else(|| "—".into())}
                }
            }
            div { class: "pb-1",
                div { class: "font-mono text-xl font-semibold {sign_class(r.change_pct)}", "{pct(r.change_pct)}" }
                div { class: "text-xs text-slate-500", "{since}" }
            }
            div { class: "pb-1 text-xs text-slate-500",
                div { "5 days " span { class: "font-mono {sign_class(r.change_5d_pct)}", "{pct(r.change_5d_pct)}" } }
                div { "20 days " span { class: "font-mono {sign_class(r.change_20d_pct)}", "{pct(r.change_20d_pct)}" } }
            }
            div { class: "ml-auto pb-1 text-right text-xs text-slate-500",
                div {
                    "last trade "
                    {r.last_trade_ns.map(|t| ago(now, t)).unwrap_or_else(|| "—".into())}
                }
                div { class: "mt-1",
                    crate::components::ui::DisplayOnly { why: "SOXL's price is never scored, graded or recommended from (DECISIONS 45).".to_string() }
                }
            }
        }
        div { class: "mt-3 flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-slate-500",
            div { role: "group", "aria-label": "Trend range", class: "flex gap-1 rounded-md bg-slate-100 p-0.5",
                for (label, n) in TREND_RANGES {
                    button {
                        key: "{label}",
                        r#type: "button",
                        "aria-pressed": if range() == n { "true" } else { "false" },
                        class: if range() == n { "min-h-7 rounded bg-white px-2.5 font-mono text-xs font-semibold text-slate-900 shadow-sm" } else { "min-h-7 rounded px-2.5 font-mono text-xs text-slate-600 hover:text-slate-900" },
                        onclick: move |_| range.set(n),
                        "{label}"
                    }
                }
            }
            if range() == DAY {
                div { role: "group", "aria-label": "Candle width", class: "flex gap-1 rounded-md bg-slate-100 p-0.5",
                    for m in crate::screens::watch_price::DAY_WIDTHS {
                        button {
                            key: "{m}",
                            r#type: "button",
                            "aria-pressed": if width() == m { "true" } else { "false" },
                            class: if width() == m { "min-h-7 rounded bg-white px-2.5 font-mono text-xs font-semibold text-slate-900 shadow-sm" } else { "min-h-7 rounded px-2.5 font-mono text-xs text-slate-600 hover:text-slate-900" },
                            onclick: move |_| width.set(m),
                            "{m}m"
                        }
                    }
                }
                span { class: "ml-auto",
                    "Today's trading day, every hour it trades (night, pre-market, regular, after-hours); VWAP from 09:30 ET. Refreshes every minute."
                }
            } else {
                span {
                    span { class: "mr-1 inline-block h-0.5 w-3 align-middle", style: "background:{SMA20_COLOUR}" }
                    "20-day average "
                    span { class: "font-mono text-slate-700", {avg(view.sma20_last)} }
                }
                span {
                    span { class: "mr-1 inline-block h-0.5 w-3 align-middle", style: "background:{SMA50_COLOUR}" }
                    "50-day average "
                    span { class: "font-mono text-slate-700", {avg(view.sma50_last)} }
                }
                span { class: "ml-auto", "Daily bars, split-adjusted, regular hours; the last is today's while it trades" }
            }
        }
        div { class: "mt-2",
            if range() == DAY {
                crate::screens::watch_price::SoxlDay { minutes: width() }
            } else {
                TrendChart { candles: view.candles, lines: view.lines }
            }
        }
        }
    }
}

/// The trend chart's ranges, in sessions.
/// "1D" ([`DAY`]) is today's intraday chart, the default; the rest are daily
/// candles over that many sessions.
pub const TREND_RANGES: [(&str, usize); 4] = [("1D", DAY), ("3M", 63), ("6M", 126), ("9M", 180)];
/// The intraday range in [`TREND_RANGES`].
pub const DAY: usize = 0;
const SMA20_COLOUR: &str = "#d97706";
const SMA50_COLOUR: &str = "#2563eb";

/// What the trend chart draws for the last `sessions` sessions.
#[derive(Debug, Clone, PartialEq)]
pub struct TrendView {
    pub candles: Vec<crate::components::chart::Candle>,
    /// `(title, colour, points)` for the chart's lines.
    pub lines: Vec<crate::components::chart::ChartLine>,
    /// The averages at the last session, in decimal, for the legend.
    pub sma20_last: Option<Decimal>,
    pub sma50_last: Option<Decimal>,
}

/// The simple moving average of `closes` over `n`, one value per close
/// from the `n`-th on (`None` before it), in decimal.
pub fn sma(closes: &[Decimal], n: usize) -> Vec<Option<Decimal>> {
    let mut out = Vec::with_capacity(closes.len());
    let mut sum = Decimal::ZERO;
    for (i, c) in closes.iter().enumerate() {
        sum += *c;
        if i >= n {
            sum -= closes[i - n];
        }
        out.push((n > 0 && i + 1 >= n).then(|| sum / Decimal::from(n as u64)));
    }
    out
}

/// The averages run over the whole history, so a 50-day line starts at the
/// left edge of a 3- or 6-month view; then the view keeps its last
/// `sessions`. A bar whose date does not parse is left out.
pub fn trend_view(bars: &[contracts::watch::TrendBar], sessions: usize) -> TrendView {
    use crate::ideas::market::session_ts_ns;
    use rust_decimal::prelude::ToPrimitive;
    let bars: Vec<(i64, &contracts::watch::TrendBar)> = bars
        .iter()
        .filter_map(|b| Some((session_ts_ns(&b.session)?, b)))
        .collect();
    let closes: Vec<Decimal> = bars.iter().map(|(_, b)| b.close).collect();
    let (s20, s50) = (sma(&closes, 20), sma(&closes, 50));
    let skip = bars.len().saturating_sub(sessions);
    let f = |d: Decimal| d.to_f64();
    let candles = bars[skip..]
        .iter()
        .filter_map(|(ts, b)| {
            Some(crate::components::chart::Candle {
                ts_ns: *ts,
                open: f(b.open)?,
                high: f(b.high)?,
                low: f(b.low)?,
                close: f(b.close)?,
            })
        })
        .collect();
    let line = |s: &[Option<Decimal>]| -> Vec<(i64, f64)> {
        bars.iter()
            .zip(s)
            .skip(skip)
            .filter_map(|((ts, _), v)| Some((*ts, f((*v)?)?)))
            .collect()
    };
    TrendView {
        candles,
        lines: vec![
            ("20-day".into(), SMA20_COLOUR.into(), line(&s20)),
            ("50-day".into(), SMA50_COLOUR.into(), line(&s50)),
        ],
        sma20_last: s20.last().copied().flatten().map(|d| d.round_dp(2)),
        sma50_last: s50.last().copied().flatten().map(|d| d.round_dp(2)),
    }
}

/// The board's optional columns, each shown only when some row has a
/// value: overnight, Rel vol is empty on every row and the short moves on
/// most (operator review 2026-12-16).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Columns {
    /// Some row has a move over any of the windows: the picker stays
    /// reachable when the picked window is empty.
    pub moves: bool,
    pub rel_volume: bool,
}

impl Columns {
    pub fn of(rows: &[BoardRow]) -> Self {
        Columns {
            moves: rows.iter().any(|r| {
                r.move_5m_atr.is_some() || r.move_15m_atr.is_some() || r.move_window_atr.is_some()
            }),
            rel_volume: rows.iter().any(|r| r.rel_volume.is_some()),
        }
    }
}

/// A stock's forward P/E and PEG, from its fundamentals row.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Fwd {
    pub pe: Option<Decimal>,
    pub peg: Option<Decimal>,
}

/// Forward figures by symbol, for the stocks that have any.
pub type Forward = std::collections::BTreeMap<String, Fwd>;

pub fn forward_map(rows: &[contracts::watch::WatchFundamentals]) -> Forward {
    rows.iter()
        .filter(|f| f.forward_pe.is_some() || f.forward_peg.is_some())
        .map(|f| {
            (
                f.symbol.clone(),
                Fwd {
                    pe: f.forward_pe,
                    peg: f.forward_peg,
                },
            )
        })
        .collect()
}

/// A valuation multiple to one decimal (two under 10 for PEG-sized
/// figures): "n/m" when zero or negative (no earnings to divide by), "—"
/// when absent.
pub fn multiple(d: Option<Decimal>, unit: &str) -> String {
    match d {
        None => "—".into(),
        Some(d) if d <= Decimal::ZERO => "n/m".into(),
        Some(d) if d < Decimal::from(10) && unit.is_empty() => format!("{}", d.round_dp(2)),
        Some(d) => format!("{}{unit}", d.round_dp(1)),
    }
}

/// The move column's windows: 5 and 15 minutes, then the move window's
/// own length (30 by default), each once (operator 2026-12-16).
pub fn move_windows(mins: i64) -> Vec<i64> {
    let mut v = vec![5, 15, mins];
    v.sort_unstable();
    v.dedup();
    v
}

/// The picked window in minutes; 0 is the move window's.
pub fn window_minutes(picked: i64, mins: i64) -> i64 {
    if picked == 0 {
        mins
    } else {
        picked
    }
}

/// A row's move over `win` minutes, in ATRs: the move window's own figure
/// when `win` is its length.
pub fn row_move(r: &BoardRow, win: i64, mins: i64) -> Option<Decimal> {
    if win == mins {
        r.move_window_atr
    } else if win == 5 {
        r.move_5m_atr
    } else if win == 15 {
        r.move_15m_atr
    } else {
        None
    }
}

#[component]
fn BoardTable(
    rows: Vec<BoardRow>,
    mins: i64,
    now: i64,
    selected: Signal<Option<String>>,
    move_win: Signal<i64>,
    fwd: Forward,
) -> Element {
    let cols = Columns::of(&rows);
    let win = window_minutes(move_win(), mins);
    let show_fwd = rows.iter().any(|r| fwd.contains_key(&r.symbol));
    rsx! {
        div { class: "overflow-x-auto rounded-xl border border-slate-200 bg-white",
            table { class: "w-full text-sm",
                thead { class: "bg-slate-50 text-left text-xs uppercase tracking-wide text-slate-500",
                    tr {
                        th { class: "sticky left-0 z-10 bg-slate-50 px-3 py-2", "Name" }
                        th { class: "px-3 py-2 text-right", "Last" }
                        th { class: "px-3 py-2 text-right", "Day" }
                        if cols.moves {
                            th { class: "px-3 py-2 text-right normal-case", title: "Last price against the oldest price in the window, in ATRs. Pick the window; only the {mins}-minute one alerts",
                                div { class: "flex items-center justify-end gap-1",
                                    span { class: "uppercase", "Move (ATR)" }
                                    select {
                                        "aria-label": "Move window",
                                        class: "rounded border border-slate-300 bg-white px-1 py-0 font-mono text-[11px] normal-case text-slate-800",
                                        value: "{win}",
                                        onchange: move |e| {
                                            if let Ok(m) = e.value().parse::<i64>() {
                                                let mut w = move_win;
                                                w.set(if m == mins { 0 } else { m });
                                            }
                                        },
                                        for m in move_windows(mins) {
                                            option { key: "{m}", value: "{m}", selected: win == m, "{m} min" }
                                        }
                                    }
                                }
                            }
                        }
                        th { class: "px-3 py-2 text-right", "5 days" }
                        th { class: "px-3 py-2 text-right", "20 days" }
                        th { class: "px-3 py-2 text-right", title: "14-session ATR as a percent of the last close", "ATR" }
                        if show_fwd {
                            th { class: "px-3 py-2 text-right", title: "Price over the next year's estimated EPS (Finnhub's forwardPE, read once a day). n/m: estimated earnings are zero or negative", "Fwd P/E" }
                            th { class: "px-3 py-2 text-right", title: "Forward P/E over expected EPS growth (Finnhub's forwardPEG). Under 1: cheap for the growth expected", "Fwd PEG" }
                        }
                        if cols.rel_volume {
                            th { class: "px-3 py-2 text-right", title: "Today's volume against its 20-session pace", "Rel vol" }
                        }
                        th { class: "px-3 py-2", "20 closes" }
                        th { class: "px-3 py-2 text-right", "Trade" }
                    }
                }
                tbody { class: "divide-y divide-slate-100 font-mono",
                    for r in rows {
                        tr {
                            key: "{r.symbol}",
                            class: match r.role.as_str() {
                                "composite" => "bg-brand-dim/40",
                                "fund" | "inverse" => "text-slate-400",
                                _ => "",
                            },
                            td { class: if r.role == "composite" { "sticky left-0 z-10 bg-brand-dim px-3 py-1.5" } else { "sticky left-0 z-10 bg-white px-3 py-1.5" },
                                if r.role == "composite" {
                                    button {
                                        class: "font-semibold text-slate-900 hover:underline",
                                        title: "Show this name's events and news",
                                        onclick: {
                                            let s = r.symbol.clone();
                                            move |_| selected.set(Some(s.clone()))
                                        },
                                        "{r.symbol}"
                                    }
                                } else {
                                    // Its own page: news, events and earnings
                                    // (operator 2026-12-16).
                                    Link {
                                        to: Route::WatchSymbol { symbol: r.symbol.clone() },
                                        class: "font-semibold text-slate-900 hover:underline",
                                        title: "Open {r.symbol}'s page: news, events and earnings",
                                        "{r.symbol}"
                                    }
                                }
                                if r.role == "fund" {
                                    span { class: "ml-1 text-[10px] uppercase text-slate-500", title: "Its price is never judged or graded; its volume and short sales are read as flows", "flows only" }
                                }
                                if r.role == "inverse" {
                                    span { class: "ml-1 text-[10px] uppercase text-slate-500", title: "The 3x inverse fund: its volume and short sales are read as flows. Never recommended", "inverse · flows only" }
                                }
                                if r.role == "composite" {
                                    span { class: "ml-1 text-[10px] uppercase text-slate-500", title: "The constituents at the index weights (SOXX holdings), chained from 100", "index composite" }
                                }
                                if r.role == "market" {
                                    span { class: "ml-1 text-[10px] uppercase text-slate-500", title: "A market marker for your eyes only: no alert, score, sweep or grade reads it", "marker" }
                                }
                            }
                            td { class: "px-3 py-1.5 text-right",
                                {r.last.map(price).unwrap_or_else(|| "—".into())}
                                if r.last_source.as_deref() == Some("overnight") {
                                    div { class: "text-[10px] uppercase text-slate-500", title: "Alpaca's overnight feed (20:00–04:00 ET), where trading is thin; the change is against the last regular close", "overnight" }
                                }
                            }
                            td { class: "px-3 py-1.5 text-right {sign_class(r.change_pct)}", "{pct(r.change_pct)}" }
                            if cols.moves {
                                {
                                    let m = row_move(&r, win, mins);
                                    rsx! {
                                        td { class: "px-3 py-1.5 text-right {move_class(m)}",
                                            {m.map(|m| format!("{m:+}")).unwrap_or_else(|| "—".into())}
                                        }
                                    }
                                }
                            }
                            td { class: "px-3 py-1.5 text-right {sign_class(r.change_5d_pct)}", "{pct(r.change_5d_pct)}" }
                            td { class: "px-3 py-1.5 text-right {sign_class(r.change_20d_pct)}", "{pct(r.change_20d_pct)}" }
                            td { class: "px-3 py-1.5 text-right text-slate-600",
                                {r.atr_pct.map(|a| format!("{a}%")).unwrap_or_else(|| "—".into())}
                            }
                            if show_fwd {
                                {
                                    let f = fwd.get(&r.symbol).copied().unwrap_or_default();
                                    let (fpe, fpeg) = (multiple(f.pe, "x"), multiple(f.peg, ""));
                                    rsx! {
                                        td { class: "px-3 py-1.5 text-right text-slate-600", "{fpe}" }
                                        td { class: "px-3 py-1.5 text-right text-slate-600", "{fpeg}" }
                                    }
                                }
                            }
                            if cols.rel_volume {
                                td { class: "px-3 py-1.5 text-right text-slate-600",
                                    {r.rel_volume.map(|v| format!("{v}x")).unwrap_or_else(|| "—".into())}
                                }
                            }
                            td { class: "px-3 py-1.5",
                                svg { width: "80", height: "20", view_box: "0 0 80 20",
                                    polyline {
                                        points: "{spark(&r.closes)}",
                                        fill: "none",
                                        stroke: "currentColor",
                                        stroke_width: "1.2",
                                        class: "text-slate-400",
                                    }
                                }
                            }
                            td { class: "px-3 py-1.5 text-right text-xs text-slate-500",
                                {r.last_trade_ns.map(|t| ago(now, t)).unwrap_or_else(|| "—".into())}
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
pub fn EventRow(event: WatchEvent, now: i64) -> Element {
    let e = event;
    rsx! {
        li { class: "py-2",
            div { class: "flex flex-wrap items-center gap-2",
                span { class: chip_class(severity_tone(&e.severity)), "{e.severity}" }
                span { class: "text-sm font-semibold text-slate-900", "{e.title}" }
                if !e.notify {
                    span { class: "text-[10px] uppercase text-slate-400", title: "On the board only; not sent to the phone", "board only" }
                }
                span { class: "ml-auto text-xs text-slate-500", "{format_et_day_hm(e.observed_at_ns, now)}" }
            }
            p { class: "mt-0.5 whitespace-pre-line text-xs text-slate-600", "{e.detail}" }
            if let Some(u) = e.url.clone().filter(|u| u.starts_with("https://") || u.starts_with("http://")) {
                a { class: "text-xs text-brand-strong hover:underline", href: "{u}", target: "_blank", rel: "noopener noreferrer", "source" }
            }
        }
    }
}

#[component]
pub fn EventGroup(severity: String, pattern: String, events: Vec<WatchEvent>, now: i64) -> Element {
    let label = group_label(&events, &pattern);
    let mut seen: Vec<String> = Vec::new();
    for e in events.iter() {
        if !seen.contains(&e.symbol) {
            seen.push(e.symbol.clone());
        }
    }
    let names = seen.join(", ");
    let latest = events
        .iter()
        .map(|e| e.observed_at_ns)
        .max()
        .unwrap_or_default();
    rsx! {
        li { class: "py-2",
            details {
                summary { class: "flex cursor-pointer list-none flex-wrap items-center gap-2",
                    span { class: chip_class(severity_tone(&severity)), "{severity}" }
                    span { class: "text-sm font-semibold text-slate-900", "{label}" }
                    span { class: "ml-auto text-xs text-slate-500", "{format_et_day_hm(latest, now)}" }
                    span { class: "w-full text-xs text-slate-600", "{names}" }
                }
                ul { class: "ml-3 mt-1 border-l-2 border-slate-200 pl-3",
                    for e in events.iter().cloned() {
                        EventRow { key: "{e.id}", event: e, now }
                    }
                }
            }
        }
    }
}

#[component]
pub fn NewsRow(item: WatchNews, now: i64) -> Element {
    let n = item;
    let link = n
        .url
        .clone()
        .filter(|u| u.starts_with("https://") || u.starts_with("http://"));
    rsx! {
        li { class: "py-2",
            div { class: "flex flex-wrap items-center gap-2",
                span { class: "font-mono text-xs text-slate-500",
                    for (i, sym) in n.symbols.iter().enumerate() {
                        // A plain link, so the row renders outside a Router.
                        span { key: "{sym}",
                            if i > 0 { ", " }
                            a { href: "/watch/{sym}", class: "hover:underline", "{sym}" }
                        }
                    }
                }
                if let Some(t) = n.triage.clone() {
                    span { class: chip_class(sentiment_tone(&t.sentiment)), "{t.sentiment}" }
                    if t.impact == "major" {
                        span { class: chip_class(impact_tone(&t.impact)), "{t.impact}" }
                    }
                } else {
                    span { class: chip_class(Tone::Neutral), title: "Triage state", "{n.triage_state}" }
                }
                span { class: "ml-auto text-xs text-slate-500", "{format_et_day_hm(n.published_at_ns, now)}" }
            }
            if let Some(u) = link {
                a { class: "mt-0.5 block text-sm text-slate-900 hover:underline", href: "{u}", target: "_blank", rel: "noopener noreferrer", "{n.headline}" }
            } else {
                p { class: "mt-0.5 text-sm text-slate-900", "{n.headline}" }
            }
            if let Some(t) = n.triage.clone().filter(|t| !t.note.is_empty()) {
                p { class: "text-xs text-slate-600", "{t.note}" }
            }
            if let Some(p) = n.publisher.clone() {
                p { class: "text-[11px] text-slate-400", "{p}" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::watch::{TriageBudget, WatchBoard, WatchHeartbeat};
    use rust_decimal_macros::dec;

    fn row(sym: &str, role: &str, change: Option<Decimal>) -> BoardRow {
        BoardRow {
            symbol: sym.into(),
            role: role.into(),
            last: None,
            last_trade_ns: None,
            prev_close: None,
            change_pct: change,
            change_5d_pct: None,
            change_20d_pct: None,
            atr14: None,
            atr_pct: None,
            move_window_atr: None,
            move_5m_atr: None,
            move_15m_atr: None,
            last_source: None,
            rel_volume: None,
            closes: vec![],
        }
    }

    #[test]
    fn a_column_with_no_value_on_any_row_is_left_out() {
        let mut a = row("NVDA", "constituent", None);
        let b = row("AMD", "constituent", None);
        let none = Columns::of(&[a.clone(), b.clone()]);
        assert_eq!(
            none,
            Columns {
                moves: false,
                rel_volume: false
            }
        );
        a.move_15m_atr = Some(dec!(0.02));
        let some = Columns::of(&[a, b]);
        assert!(some.moves && !some.rel_volume);
    }

    #[test]
    fn forward_multiples_read_plainly() {
        assert_eq!(multiple(Some(dec!(14.47479)), "x"), "14.5x");
        assert_eq!(multiple(Some(dec!(0.2569)), ""), "0.26");
        assert_eq!(multiple(Some(dec!(-3.2)), "x"), "n/m");
        assert_eq!(multiple(None, ""), "—");
        let rows = vec![contracts::watch::WatchFundamentals {
            symbol: "NVDA".into(),
            as_of: "2026-12-17".into(),
            revenue_growth_ttm_yoy: None,
            revenue_growth_quarterly_yoy: None,
            gross_margin_ttm: None,
            operating_margin_ttm: None,
            net_margin_ttm: None,
            pe_ttm: None,
            ps_ttm: None,
            forward_pe: Some(dec!(14.5)),
            forward_peg: None,
            raw: None,
        }];
        let m = forward_map(&rows);
        assert_eq!(m["NVDA"].pe, Some(dec!(14.5)));
    }

    #[test]
    fn the_move_column_reads_the_picked_window() {
        let mut r = row("NVDA", "constituent", None);
        r.move_5m_atr = Some(dec!(0.1));
        r.move_15m_atr = Some(dec!(0.2));
        r.move_window_atr = Some(dec!(0.3));
        assert_eq!(move_windows(30), vec![5, 15, 30]);
        assert_eq!(move_windows(15), vec![5, 15]);
        assert_eq!(window_minutes(0, 30), 30);
        assert_eq!(row_move(&r, 5, 30), Some(dec!(0.1)));
        assert_eq!(row_move(&r, 15, 30), Some(dec!(0.2)));
        assert_eq!(row_move(&r, 30, 30), Some(dec!(0.3)));
        // A move window of 15 minutes reads its own figure.
        assert_eq!(row_move(&r, 15, 15), Some(dec!(0.3)));
    }

    #[test]
    fn the_fund_leads_then_the_worst_day_first() {
        let rows = vec![
            row("NVDA", "constituent", Some(dec!(1.2))),
            row("AMD", "constituent", Some(dec!(-3.1))),
            row("SOXL", "fund", Some(dec!(-6))),
            row("ARM", "constituent", None),
            row("MU", "constituent", Some(dec!(-0.5))),
            row("INDEX", "composite", Some(dec!(-2))),
        ];
        let order: Vec<String> = sort_rows(&rows).into_iter().map(|r| r.symbol).collect();
        assert_eq!(order, vec!["INDEX", "SOXL", "AMD", "MU", "NVDA", "ARM"]);
    }

    #[test]
    fn breadth_counts_constituents_only() {
        let rows = vec![
            row("SOXL", "fund", Some(dec!(-6))),
            row("A", "constituent", Some(dec!(-2))),
            row("B", "constituent", Some(dec!(1))),
            row("C", "constituent", Some(dec!(-1))),
            row("D", "constituent", Some(dec!(0))),
            row("E", "constituent", None),
        ];
        assert_eq!(breadth(&rows), (1, 2, 2, Some(dec!(-0.5))));
        assert_eq!(breadth(&[]), (0, 0, 0, None));
    }

    #[test]
    fn figures_read_as_signed_percents_and_unknown_is_a_dash() {
        assert_eq!(pct(Some(dec!(1.25))), "+1.25%");
        assert_eq!(pct(Some(dec!(-0.40))), "−0.40%");
        assert_eq!(pct(Some(dec!(0))), "+0%");
        assert_eq!(pct(None), "—");
        assert_eq!(move_class(Some(dec!(-1.2))), "font-semibold text-down");
        assert_eq!(move_class(Some(dec!(0.4))), "text-slate-600");
    }

    #[test]
    fn the_status_says_never_ran_stale_and_failing_apart() {
        let s = 1_000_000_000i64;
        let never = WatchBoardView {
            board: None,
            heartbeat: None,
            updated_at_ns: None,
        };
        assert_eq!(watch_status(&never, 0).0, Tone::Neutral);
        let mut v = WatchBoardView {
            board: Some(WatchBoard {
                as_of_ns: 0,
                session_phase: Some("pre_market".into()),
                move_window_mins: 30,
                rows: vec![],
                weights: Default::default(),
                trend: Vec::new(),
                market: Some(contracts::watch::WatchMarket {
                    today: "2026-12-16".into(),
                    today_session: None,
                    next_session: None,
                }),
            }),
            heartbeat: Some(WatchHeartbeat {
                last_tick_ns: 1_000 * s,
                last_news_poll_ns: Some(1_000 * s),
                last_error: None,
            }),
            updated_at_ns: None,
        };
        let (tone, text) = watch_status(&v, 1_060 * s);
        assert_eq!(tone, Tone::Good);
        assert_eq!(
            text,
            "Last tick 60s ago · session pre market · news polled 60s ago"
        );
        assert_eq!(watch_status(&v, 1_700 * s).0, Tone::Bad);
        v.heartbeat.as_mut().unwrap().last_error = Some("news".into());
        let (tone, text) = watch_status(&v, 1_060 * s);
        assert_eq!(tone, Tone::Warn);
        assert!(text.ends_with("last tick failed at: news"));
        // No calendar: said once, in the status line.
        v.heartbeat.as_mut().unwrap().last_error = None;
        v.board.as_mut().unwrap().market = None;
        let (tone, text) = watch_status(&v, 1_060 * s);
        assert_eq!(tone, Tone::Warn);
        assert!(text.ends_with("calendar unread: session hours unconfirmed"));
    }

    #[test]
    fn the_budget_line_says_when_triage_is_off() {
        let b = WatchBudgetView {
            budget: TriageBudget {
                day: "2026-11-30".into(),
                spent_usd: dec!(0.01234567),
                reserved_usd: dec!(0),
                cap_usd: dec!(10),
                pending: 3,
            },
            triage_enabled: true,
        };
        assert_eq!(budget_line(&b), "Triage today: $0.0123 of $10 · 3 waiting");
        let off = WatchBudgetView {
            triage_enabled: false,
            ..b
        };
        assert!(budget_line(&off).starts_with("News triage is off"));
    }

    #[test]
    fn an_event_and_a_news_item_render_with_a_link_only_when_it_is_http() {
        let e = WatchEvent {
            id: 3,
            kind: "move".into(),
            symbol: "NVDA".into(),
            severity: "page".into(),
            title: "NVDA DOWN 3.1 ATR IN 30 MIN".into(),
            detail: "<b>not markup</b>".into(),
            url: Some("javascript:alert(1)".into()),
            observed_at_ns: 0,
            created_at_ns: 0,
            notify: true,
            news_id: None,
        };
        let html = crate::testing::render(EventRow, EventRowProps { event: e, now: 0 });
        assert!(html.contains("NVDA DOWN 3.1 ATR IN 30 MIN"));
        assert!(html.contains("&#60;b&#62;not markup&#60;/b&#62;"), "{html}");
        assert!(!html.contains("javascript:"), "{html}");
        let n = WatchNews {
            id: 4,
            published_at_ns: 0,
            publisher: Some("Benzinga".into()),
            headline: "Chipmaker cuts guidance".into(),
            summary: None,
            url: Some("https://example.com/a".into()),
            symbols: vec!["NVDA".into(), "AMD".into()],
            triage_state: "done".into(),
            triage: Some(contracts::watch::NewsTriage {
                sentiment: "negative".into(),
                impact: "major".into(),
                note: "Outlook lowered.".into(),
            }),
            triage_error: None,
        };
        let html = crate::testing::render(NewsRow, NewsRowProps { item: n, now: 0 });
        assert!(html.contains("href=\"https://example.com/a\""), "{html}");
        assert!(
            html.contains("href=\"/watch/NVDA\"") && html.contains("href=\"/watch/AMD\""),
            "{html}"
        );
        assert!(html.contains("negative") && html.contains("major"));
        assert!(html.contains("Outlook lowered."));
    }

    fn ev(id: i64, sym: &str, severity: &str, title: &str, min: i64) -> WatchEvent {
        WatchEvent {
            id,
            kind: "gap".into(),
            symbol: sym.into(),
            severity: severity.into(),
            title: title.into(),
            detail: String::new(),
            url: None,
            observed_at_ns: min * 60_000_000_000,
            created_at_ns: 0,
            notify: true,
            news_id: None,
        }
    }

    #[test]
    fn an_event_pattern_drops_the_symbol_and_the_figures() {
        let e = ev(1, "CBRS", "page", "CBRS GAP DOWN 10.8% AT THE OPEN", 0);
        assert_eq!(event_pattern(&e), "GAP DOWN … AT THE OPEN");
        let v = ev(2, "SOXL", "info", "SOXL VOLUME 3.2X ITS PACE", 0);
        assert_eq!(event_pattern(&v), "VOLUME … ITS PACE");
        let a = ev(3, "CBRS", "page", "CBRS GAP DOWN 12.1% AT THE OPEN", 0);
        let b = ev(4, "AMD", "page", "AMD GAP DOWN 8.4% AT THE OPEN", 0);
        let pat = event_pattern(&a);
        assert_eq!(
            group_label(&[a.clone(), b.clone()], &pat),
            "2 names: GAP DOWN … AT THE OPEN"
        );
        assert_eq!(
            group_label(&[a, b, e], &pat),
            "2 names, 3 events: GAP DOWN … AT THE OPEN"
        );
    }

    #[test]
    fn three_of_a_kind_close_together_read_as_one_row() {
        let list = vec![
            ev(1, "CBRS", "page", "CBRS GAP DOWN 10.8% AT THE OPEN", 576),
            ev(2, "CRDO", "page", "CRDO GAP DOWN 8.2% AT THE OPEN", 576),
            ev(3, "ENTG", "page", "ENTG GAP DOWN 6.3% PRE-MARKET", 568),
            ev(4, "ALAB", "page", "ALAB GAP DOWN 8.2% AT THE OPEN", 576),
            ev(5, "QCOM", "page", "QCOM GAP DOWN 4.4% PRE-MARKET", 540),
            ev(6, "TXN", "warn", "TXN GAP DOWN 2.2% PRE-MARKET", 539),
            // The same kind a day earlier stays apart.
            ev(
                7,
                "AMAT",
                "page",
                "AMAT GAP DOWN 6.2% AT THE OPEN",
                576 - 1440,
            ),
        ];
        let items = group_events(&list);
        assert_eq!(items.len(), 5, "{items:?}");
        match &items[0] {
            EventItem::Group {
                severity,
                pattern,
                events,
            } => {
                assert_eq!(severity, "page");
                assert_eq!(pattern, "GAP DOWN … AT THE OPEN");
                let ids: Vec<i64> = events.iter().map(|e| e.id).collect();
                assert_eq!(ids, vec![1, 2, 4]);
            }
            other => panic!("{other:?}"),
        }
        let rest: Vec<i64> = items[1..]
            .iter()
            .map(|i| match i {
                EventItem::One(e) => e.id,
                EventItem::Group { .. } => -1,
            })
            .collect();
        assert_eq!(rest, vec![3, 5, 6, 7], "a pair and a warn stay single");
    }

    #[test]
    fn an_overnight_session_of_gaps_reads_as_one_row() {
        // Newest first, as the list comes: 20:26 to 21:32 ET, hours apart.
        let list = vec![
            ev(1, "TER", "warn", "TER GAP UP 2.0% OVERNIGHT", 1276),
            ev(2, "ARM", "warn", "ARM GAP UP 2.5% OVERNIGHT", 1275),
            ev(3, "UMC", "warn", "UMC GAP UP 4.1% OVERNIGHT", 1231),
            ev(4, "ASX", "warn", "ASX GAP UP 3.0% OVERNIGHT", 1226),
            ev(5, "UMC", "warn", "UMC GAP UP 2.0% OVERNIGHT", 1170),
        ];
        let items = group_events(&list);
        assert_eq!(items.len(), 1);
        match &items[0] {
            EventItem::Group {
                events, pattern, ..
            } => {
                assert_eq!(events.len(), 5);
                assert_eq!(
                    group_label(events, pattern),
                    "4 names, 5 events: GAP UP … OVERNIGHT"
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_board_price_reads_to_the_cent_and_the_filter_lists_the_stocks() {
        assert_eq!(price(dec!(80.4721)), "80.47");
        assert_eq!(price(dec!(161.9282)), "161.93");
        assert_eq!(price(dec!(40)), "40");
        let v = WatchBoardView {
            board: Some(WatchBoard {
                as_of_ns: 0,
                session_phase: None,
                move_window_mins: 30,
                rows: vec![
                    row("NVDA", "constituent", None),
                    row("SOXL", "fund", None),
                    row("AMD", "constituent", None),
                    row("INDEX", "composite", None),
                ],
                weights: Default::default(),
                trend: Vec::new(),
                market: None,
            }),
            heartbeat: None,
            updated_at_ns: None,
        };
        assert_eq!(filter_symbols(&v), vec!["AMD", "NVDA"]);
    }

    #[test]
    fn markers_sort_after_the_funds_and_show_an_overnight_price() {
        let mut q = row("QQQ", "market", Some(dec!(0.4)));
        q.last = Some(dec!(512.3456));
        q.last_source = Some("overnight".into());
        let rows = vec![
            row("AMD", "constituent", Some(dec!(-1))),
            q,
            row("SOXL", "fund", Some(dec!(-6))),
            row("INDEX", "composite", Some(dec!(-2))),
        ];
        let order: Vec<String> = sort_rows(&rows).into_iter().map(|r| r.symbol).collect();
        assert_eq!(order, vec!["INDEX", "SOXL", "QQQ", "AMD"]);
        let (up, down, _, _) = breadth(&rows);
        assert_eq!((up, down), (0, 1), "a marker is not in the breadth");
    }

    fn board_with(rows: Vec<BoardRow>, phase: &str, session: bool, as_of_ns: i64) -> WatchBoard {
        WatchBoard {
            as_of_ns,
            session_phase: Some(phase.into()),
            move_window_mins: 30,
            rows,
            weights: Default::default(),
            trend: Vec::new(),
            market: Some(contracts::watch::WatchMarket {
                today: "2026-12-06".into(),
                today_session: session.then(|| contracts::watch::MarketDay {
                    date: "2026-12-06".into(),
                    open: "09:30".into(),
                    close: "16:00".into(),
                }),
                next_session: None,
            }),
        }
    }

    #[test]
    fn the_funds_and_markers_get_their_own_table() {
        let rows = vec![
            row("AMD", "constituent", Some(dec!(-1))),
            row("QQQ", "market", Some(dec!(0.4))),
            row("SOXS", "inverse", Some(dec!(6))),
            row("SOXL", "fund", Some(dec!(-6))),
            row("INDEX", "composite", Some(dec!(-2))),
        ];
        let (index, outside) = split_rows(&rows);
        let syms = |v: &[BoardRow]| v.iter().map(|r| r.symbol.clone()).collect::<Vec<_>>();
        assert_eq!(syms(&index), vec!["INDEX", "AMD"]);
        assert_eq!(syms(&outside), vec!["SOXL", "SOXS", "QQQ"]);
    }

    #[test]
    fn the_soxl_hero_reads_the_fund_row_and_names_a_closed_day_change() {
        let mut soxl = row("SOXL", "fund", Some(dec!(-0.84)));
        soxl.last = Some(dec!(37.8812));
        // Sunday 2026-12-06 18:00 PT (02:00Z Monday): no session today.
        let sunday = board_with(
            vec![soxl.clone(), row("AMD", "constituent", None)],
            "closed",
            false,
            1_796_608_800_000_000_000,
        );
        assert!(since_last_close(&sunday));
        let html = crate::testing::render(
            SoxlHero,
            SoxlHeroProps {
                board: sunday,
                now: 1_796_608_800_000_000_000,
            },
        );
        assert!(html.contains("37.88"), "{html}");
        assert!(html.contains("since the last close"));
        // A session day in pre-market reads as today's change.
        let pre = board_with(vec![soxl], "pre_market", true, 1_796_608_800_000_000_000);
        assert!(!since_last_close(&pre));
        let html = crate::testing::render(SoxlHero, SoxlHeroProps { board: pre, now: 0 });
        assert!(html.contains("today"));
        // No fund on the board: no hero.
        let none = board_with(vec![row("AMD", "constituent", None)], "regular", true, 0);
        let html = crate::testing::render(
            SoxlHero,
            SoxlHeroProps {
                board: none,
                now: 0,
            },
        );
        assert!(!html.contains("for your eyes only"));
    }

    fn tbar(day: u32, close: Decimal) -> contracts::watch::TrendBar {
        // 28-day months keep the dates valid and in order.
        contracts::watch::TrendBar {
            session: format!("2026-{:02}-{:02}", 1 + day / 28, 1 + day % 28),
            open: close,
            high: close + dec!(1),
            low: close - dec!(1),
            close,
            volume: dec!(1000),
        }
    }

    #[test]
    fn the_moving_average_starts_at_its_nth_close() {
        let c = [dec!(1), dec!(2), dec!(3), dec!(4)];
        assert_eq!(
            sma(&c, 2),
            vec![None, Some(dec!(1.5)), Some(dec!(2.5)), Some(dec!(3.5))]
        );
        assert_eq!(sma(&c, 5), vec![None; 4]);
        assert_eq!(sma(&c, 0), vec![None; 4]);
    }

    #[test]
    fn the_trend_view_averages_the_whole_history_then_keeps_the_range() {
        let bars: Vec<_> = (0..180).map(|d| tbar(d, Decimal::from(100 + d))).collect();
        let v = trend_view(&bars, 63);
        assert_eq!(v.candles.len(), 63);
        // The 50-day line covers the whole 63-session view, not just its
        // last 14 sessions.
        assert_eq!(v.lines[1].2.len(), 63);
        assert_eq!(v.lines[1].2.first().unwrap().0, v.candles[0].ts_ns);
        // Closes 230..=279 average 254.5; 260..=279 average 269.5.
        assert_eq!(v.sma50_last, Some(dec!(254.5)));
        assert_eq!(v.sma20_last, Some(dec!(269.5)));
        // Too short a history: no average, still candles.
        let v = trend_view(&bars[..10], 126);
        assert_eq!(v.candles.len(), 10);
        assert!(v.lines.iter().all(|l| l.2.is_empty()));
        assert_eq!(v.sma20_last, None);
        // A bad date is left out.
        let mut bad = tbar(0, dec!(5));
        bad.session = "2026-13-01".into();
        assert!(trend_view(&[bad], 63).candles.is_empty());
    }

    #[test]
    fn the_hero_carries_the_trend_and_its_averages() {
        let mut soxl = row("SOXL", "fund", Some(dec!(1)));
        soxl.last = Some(dec!(40));
        let mut b = board_with(vec![soxl], "regular", true, 0);
        b.trend = (0..60).map(|d| tbar(d, Decimal::from(100 + d))).collect();
        let html = crate::testing::render(
            SoxlHero,
            SoxlHeroProps {
                board: b.clone(),
                now: 0,
            },
        );
        // The day opens first, at five-minute candles, with 1m and 15m beside.
        assert_eq!(TREND_RANGES[0], ("1D", DAY));
        assert!(html.contains("trading day, every hour it trades"), "{html}");
        for w in ["1m", "5m", "15m", "6M"] {
            assert!(html.contains(w), "{w}: {html}");
        }
        assert!(!html.contains("20-day average"), "{html}");
        // The daily view's averages: closes 140..=159 average 149.5.
        assert_eq!(trend_view(&b.trend, 126).sma20_last, Some(dec!(149.50)));
    }

    #[test]
    fn a_minor_news_item_has_no_impact_badge() {
        let n = WatchNews {
            id: 5,
            published_at_ns: 0,
            publisher: None,
            headline: "Analyst nudges a target".into(),
            summary: None,
            url: None,
            symbols: vec!["MU".into()],
            triage_state: "done".into(),
            triage: Some(contracts::watch::NewsTriage {
                sentiment: "positive".into(),
                impact: "minor".into(),
                note: String::new(),
            }),
            triage_error: None,
        };
        let html = crate::testing::render(NewsRow, NewsRowProps { item: n, now: 0 });
        assert!(html.contains("positive"));
        assert!(!html.contains("minor"), "{html}");
    }

    #[test]
    fn a_symbol_filter_is_a_ticker_or_nothing() {
        use crate::api::watch_symbol_param;
        assert_eq!(watch_symbol_param(&Some("NVDA".into())), "&symbol=NVDA");
        assert_eq!(watch_symbol_param(&Some("NV&DA".into())), "");
        assert_eq!(watch_symbol_param(&Some("../x".into())), "");
        assert_eq!(watch_symbol_param(&None), "");
    }
}
