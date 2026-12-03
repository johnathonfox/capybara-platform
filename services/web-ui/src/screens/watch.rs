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
use crate::components::idea_status::ago;
use crate::components::ui::{chip_class, format_et_day_hm, now_ns, use_tick, Tone};
use crate::screens::net_worth::chart_points;

/// Rows in board order: the index composite, then the fund and the inverse
/// fund (flows only), then the constituents worst day first (a name with no change yet
/// last), ties by symbol.
pub fn sort_rows(rows: &[BoardRow]) -> Vec<BoardRow> {
    let mut v = rows.to_vec();
    v.sort_by(|a, b| {
        let rank = |r: &BoardRow| match r.role.as_str() {
            "composite" => 0,
            "fund" => 1,
            "inverse" => 2,
            _ => 3,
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
    let tone = if age_s > 600 {
        Tone::Bad
    } else if hb.last_error.is_some() {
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

#[component]
pub fn Watch() -> Element {
    let mut selected = use_signal(|| None::<String>);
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
    let mut earnings = use_resource(crate::api::watch_earnings);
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

    rsx! {
        div { class: "min-w-0",
            div { class: "mx-auto max-w-7xl p-6",
                h1 { class: "mb-1 text-2xl font-bold tracking-tight text-slate-900", "Index watch" }
                p { class: "mb-4 text-sm text-slate-600",
                    "The SOXL desk's underlying stocks, watched around the clock. The desk itself is paused: nothing here trades or changes an order. Falls and gaps down, and news triaged negative or major, are sent to Telegram. The desk's recommendations appear under Notifications: unvalidated, and graded below."
                }
                crate::screens::watch_price::PriceCharts {}
                crate::screens::watch_desk::DeskSection {
                    scores: scores(),
                    recs: recs(),
                    record: record(),
                    sweeps: sweeps(),
                    morning: morning(),
                    flows: flows(),
                    earnings: earnings(),
                    now,
                }
                match board() {
                    None => rsx! { p { class: "text-sm text-slate-500", "Loading the board…" } },
                    Some(Err(_)) => rsx! {
                        p { class: "rounded-lg border border-red-200 bg-red-50 p-3 text-sm text-red-800",
                            "Could not load the board from core-api. This is unknown, not all clear."
                        }
                    },
                    Some(Ok(v)) => rsx! { BoardSection { view: v.clone(), now, selected } },
                }
                crate::screens::watch_prints::PrintsPanel {
                    weights: match board() {
                        Some(Ok(v)) => v.board.as_ref().map(|b| b.weights.clone()).unwrap_or_default(),
                        _ => Default::default(),
                    },
                }
                match budget() {
                    Some(Ok(b)) => rsx! { p { class: "mt-2 text-xs text-slate-500", "{budget_line(&b)}" } },
                    Some(Err(_)) => rsx! { p { class: "mt-2 text-xs text-amber-800", "Triage budget: could not load." } },
                    None => rsx! {},
                }
                if let Some(sym) = selected() {
                    div { class: "mt-4 flex items-center gap-2 text-sm",
                        span { class: "text-slate-600", "Showing " }
                        span { class: chip_class(Tone::Info), "{sym}" }
                        button {
                            class: "rounded border border-slate-300 px-2 py-0.5 text-xs text-slate-700 hover:bg-slate-50",
                            onclick: move |_| selected.set(None),
                            "Show all"
                        }
                    }
                }
                div { class: "mt-4 grid gap-4 lg:grid-cols-2",
                    section { class: "rounded-xl border border-slate-200 bg-white p-4",
                        h2 { class: "mb-2 text-sm font-semibold text-slate-800", "Events" }
                        match events() {
                            None => rsx! { p { class: "text-sm text-slate-500", "Loading…" } },
                            Some(Err(_)) => rsx! { p { class: "text-sm text-red-800", "Could not load events." } },
                            Some(Ok(v)) if v.events.is_empty() => rsx! {
                                p { class: "text-sm text-slate-500", "No events yet." }
                            },
                            Some(Ok(v)) => rsx! {
                                ul { class: "divide-y divide-slate-100",
                                    for e in v.events.iter().cloned() {
                                        EventRow { key: "{e.id}", event: e, now }
                                    }
                                }
                            },
                        }
                    }
                    section { class: "rounded-xl border border-slate-200 bg-white p-4",
                        h2 { class: "mb-2 text-sm font-semibold text-slate-800", "News" }
                        match news() {
                            None => rsx! { p { class: "text-sm text-slate-500", "Loading…" } },
                            Some(Err(_)) => rsx! { p { class: "text-sm text-red-800", "Could not load news." } },
                            Some(Ok(v)) if v.items.is_empty() => rsx! {
                                p { class: "text-sm text-slate-500", "No news yet." }
                            },
                            Some(Ok(v)) => rsx! {
                                ul { class: "divide-y divide-slate-100",
                                    for n in v.items.iter().cloned() {
                                        NewsRow { key: "{n.id}", item: n, now }
                                    }
                                }
                            },
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn BoardSection(view: WatchBoardView, now: i64, selected: Signal<Option<String>>) -> Element {
    let (tone, status) = watch_status(&view, now);
    let Some(board) = view.board.clone() else {
        return rsx! { p { class: chip_class(tone), "{status}" } };
    };
    let rows = sort_rows(&board.rows);
    let (up, down, other, median) = breadth(&board.rows);
    let mins = board.move_window_mins;
    rsx! {
        div { class: "mb-3 flex flex-wrap items-center gap-2 text-sm",
            span { class: chip_class(tone), "{status}" }
        }
        p { class: "mb-2 text-sm text-slate-700",
            "Constituents: "
            span { class: "text-up font-semibold", "{up} up" }
            ", "
            span { class: "text-down font-semibold", "{down} down" }
            if other > 0 { ", {other} flat or no trade yet" }
            " · median "
            span { class: sign_class(median), "{pct(median)}" }
            " on the day"
        }
        div { class: "overflow-x-auto rounded-xl border border-slate-200 bg-white",
            table { class: "w-full text-sm",
                thead { class: "bg-slate-50 text-left text-xs uppercase tracking-wide text-slate-500",
                    tr {
                        th { class: "px-3 py-2", "Name" }
                        th { class: "px-3 py-2 text-right", "Last" }
                        th { class: "px-3 py-2 text-right", "Day" }
                        th { class: "px-3 py-2 text-right", title: "Last price against the oldest price in the last {mins} minutes, in ATRs", "{mins} min (ATR)" }
                        th { class: "px-3 py-2 text-right", "5 days" }
                        th { class: "px-3 py-2 text-right", "20 days" }
                        th { class: "px-3 py-2 text-right", title: "14-session ATR as a percent of the last close", "ATR" }
                        th { class: "px-3 py-2 text-right", title: "Today's volume against its 20-session pace", "Rel vol" }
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
                            td { class: "px-3 py-1.5",
                                button {
                                    class: "font-semibold text-slate-900 hover:underline",
                                    title: "Show this name's events and news",
                                    onclick: {
                                        let s = r.symbol.clone();
                                        move |_| selected.set(Some(s.clone()))
                                    },
                                    "{r.symbol}"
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
                            }
                            td { class: "px-3 py-1.5 text-right",
                                {r.last.map(|l| l.to_string()).unwrap_or_else(|| "—".into())}
                            }
                            td { class: "px-3 py-1.5 text-right {sign_class(r.change_pct)}", "{pct(r.change_pct)}" }
                            td { class: "px-3 py-1.5 text-right {move_class(r.move_window_atr)}",
                                {r.move_window_atr.map(|m| format!("{m:+}")).unwrap_or_else(|| "—".into())}
                            }
                            td { class: "px-3 py-1.5 text-right {sign_class(r.change_5d_pct)}", "{pct(r.change_5d_pct)}" }
                            td { class: "px-3 py-1.5 text-right {sign_class(r.change_20d_pct)}", "{pct(r.change_20d_pct)}" }
                            td { class: "px-3 py-1.5 text-right text-slate-600",
                                {r.atr_pct.map(|a| format!("{a}%")).unwrap_or_else(|| "—".into())}
                            }
                            td { class: "px-3 py-1.5 text-right text-slate-600",
                                {r.rel_volume.map(|v| format!("{v}x")).unwrap_or_else(|| "—".into())}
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
fn EventRow(event: WatchEvent, now: i64) -> Element {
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
fn NewsRow(item: WatchNews, now: i64) -> Element {
    let n = item;
    let link = n
        .url
        .clone()
        .filter(|u| u.starts_with("https://") || u.starts_with("http://"));
    rsx! {
        li { class: "py-2",
            div { class: "flex flex-wrap items-center gap-2",
                span { class: "font-mono text-xs text-slate-500", {n.symbols.join(", ")} }
                if let Some(t) = n.triage.clone() {
                    span { class: chip_class(sentiment_tone(&t.sentiment)), "{t.sentiment}" }
                    span { class: chip_class(impact_tone(&t.impact)), "{t.impact}" }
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
            rel_volume: None,
            closes: vec![],
        }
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
                market: None,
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
        assert!(html.contains("NVDA, AMD"));
        assert!(html.contains("negative") && html.contains("major"));
        assert!(html.contains("Outlook lowered."));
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
