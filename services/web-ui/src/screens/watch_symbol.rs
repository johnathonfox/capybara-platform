//! `/watch/:symbol` (operator 2026-12-16): one stock's page from the index
//! watch. Its row from the board, its fundamentals, its earnings (next and
//! past, with surprises), and its own events and news. Read-only like
//! `/watch`: nothing here changes the account, an order or a setting.
//!
//! Every figure is what the watch computed and core-api stored, shown as
//! the decimal it is; nothing is recomputed here except an earnings surprise
//! (actual against estimate), which the desk computes the same way.

use dioxus::prelude::*;
use rust_decimal::Decimal;

use contracts::watch::{BoardRow, WatchEarnings, WatchEpsSurprise, WatchFundamentals};

use crate::app::Route;
use crate::components::ui::{chip_class, et_date, now_ns, use_tick, Tone};
use crate::screens::watch::{
    group_events, pct, price, sign_class, EventGroup, EventItem, EventRow, NewsRow,
};

/// `before the open`, `after the close`, ...
pub fn report_when(t: &str) -> &'static str {
    match t {
        "before_open" => "before the open",
        "after_close" => "after the close",
        "during_market" => "during the session",
        _ => "time not given",
    }
}

/// Actual against estimate as a percent of the estimate, one decimal;
/// `None` without both or with a zero estimate.
pub fn surprise_pct(actual: Option<Decimal>, estimate: Option<Decimal>) -> Option<Decimal> {
    match (actual, estimate) {
        (Some(a), Some(e)) if !e.is_zero() => {
            Some(((a - e) * Decimal::from(100) / e.abs()).round_dp(1))
        }
        _ => None,
    }
}

/// Dollars as `$1.23B` / `$456.7M` / `$12,345`.
pub fn dollars(d: Option<Decimal>) -> String {
    let Some(d) = d else { return "—".into() };
    let b = Decimal::from(1_000_000_000u64);
    let m = Decimal::from(1_000_000u64);
    if d.abs() >= b {
        format!("${}B", (d / b).round_dp(2))
    } else if d.abs() >= m {
        format!("${}M", (d / m).round_dp(1))
    } else {
        format!("${}", d.round_dp(0))
    }
}

fn opt(d: Option<Decimal>) -> String {
    d.map(|d| d.normalize().to_string())
        .unwrap_or_else(|| "—".into())
}

/// The next report not yet out (on or after `today`).
pub fn next_report(rows: &[WatchEarnings], today: &str) -> Option<WatchEarnings> {
    rows.iter()
        .filter(|r| {
            r.eps_actual.is_none() && r.revenue_actual.is_none() && r.date.as_str() >= today
        })
        .min_by(|a, b| a.date.cmp(&b.date))
        .cloned()
}

/// One reported quarter: EPS from the surprises (four quarters), the report
/// date and revenue from the calendar where it has the same fiscal quarter
/// (recent reports only).
#[derive(Debug, Clone, PartialEq)]
pub struct PastQuarter {
    pub fiscal_year: i64,
    pub fiscal_quarter: i64,
    pub date: Option<String>,
    pub time: Option<String>,
    pub eps_estimate: Option<Decimal>,
    pub eps_actual: Option<Decimal>,
    pub revenue_estimate: Option<Decimal>,
    pub revenue_actual: Option<Decimal>,
}

/// Reported quarters, newest first, joined on fiscal year and quarter.
pub fn past_quarters(rows: &[WatchEarnings], surprises: &[WatchEpsSurprise]) -> Vec<PastQuarter> {
    use std::collections::BTreeMap;
    let mut by_q: BTreeMap<(i64, i64), PastQuarter> = BTreeMap::new();
    for s in surprises {
        by_q.insert(
            (s.fiscal_year, s.fiscal_quarter),
            PastQuarter {
                fiscal_year: s.fiscal_year,
                fiscal_quarter: s.fiscal_quarter,
                date: None,
                time: None,
                eps_estimate: s.eps_estimate,
                eps_actual: s.eps_actual,
                revenue_estimate: None,
                revenue_actual: None,
            },
        );
    }
    for r in rows
        .iter()
        .filter(|r| r.eps_actual.is_some() || r.revenue_actual.is_some())
    {
        let (Some(fy), Some(fq)) = (r.fiscal_year, r.fiscal_quarter) else {
            continue;
        };
        let q = by_q.entry((fy, fq)).or_insert(PastQuarter {
            fiscal_year: fy,
            fiscal_quarter: fq,
            date: None,
            time: None,
            eps_estimate: r.eps_estimate,
            eps_actual: r.eps_actual,
            revenue_estimate: None,
            revenue_actual: None,
        });
        q.date = Some(r.date.clone());
        q.time = Some(r.time.clone());
        q.revenue_estimate = r.revenue_estimate;
        q.revenue_actual = r.revenue_actual;
    }
    by_q.into_values().rev().collect()
}

#[component]
pub fn WatchSymbol(symbol: String) -> Element {
    let sym = symbol.to_ascii_uppercase();
    let s1 = sym.clone();
    let s2 = sym.clone();
    let s3 = sym.clone();
    let mut board = use_resource(crate::api::watch_board);
    let mut events = use_resource(move || crate::api::watch_events(Some(s1.clone())));
    let mut news = use_resource(move || crate::api::watch_news(Some(s2.clone())));
    let mut earnings = use_resource(move || crate::api::watch_symbol_earnings(s3.clone()));
    let mut fundamentals = use_resource(crate::api::watch_fundamentals);
    let tick = use_tick(30_000);
    let mut first = use_signal(|| true);
    use_effect(move || {
        let _ = tick();
        if *first.peek() {
            first.set(false);
            return;
        }
        board.restart();
        events.restart();
        news.restart();
        earnings.restart();
        fundamentals.restart();
    });
    let now = now_ns();
    let today = et_date(now);
    let board_v = match board() {
        Some(Ok(v)) => v.board,
        _ => None,
    };
    let row: Option<BoardRow> = board_v
        .as_ref()
        .and_then(|b| b.rows.iter().find(|r| r.symbol == sym).cloned());
    let weight = board_v.as_ref().and_then(|b| b.weights.get(&sym).copied());
    let fund: Option<WatchFundamentals> = match fundamentals() {
        Some(Ok(v)) => v.rows.into_iter().find(|r| r.symbol == sym),
        _ => None,
    };

    rsx! {
        div { class: "min-w-0",
            div { class: "mx-auto max-w-5xl px-6 pb-6",
                Link { to: Route::Watch {}, class: "mt-4 inline-block text-sm text-brand-strong hover:underline", "← Index watch" }
                div { class: "mt-2 mb-4 flex flex-wrap items-baseline gap-3",
                    h1 { class: "text-2xl font-bold tracking-tight text-slate-900", "{sym}" }
                    if let Some(w) = weight {
                        span { class: chip_class(Tone::Neutral), title: "Its weight in the index composite", "{w}% of the index" }
                    }
                    if let Some(r) = row.as_ref() {
                        span { class: "font-mono text-2xl text-slate-900", {r.last.map(price).unwrap_or_else(|| "—".into())} }
                        span { class: "font-mono text-lg {sign_class(r.change_pct)}", "{pct(r.change_pct)} today" }
                    }
                }
                match (board(), row.as_ref()) {
                    (None, _) => rsx! { p { class: "text-sm text-slate-500", "Loading the board…" } },
                    (Some(Err(_)), _) => rsx! { p { class: "text-sm text-red-800", "Could not load the board." } },
                    (Some(Ok(_)), None) => rsx! {
                        p { class: "mb-4 text-sm text-slate-500", "{sym} is not on the watch's board." }
                    },
                    (Some(Ok(_)), Some(r)) => rsx! { RowStats { row: r.clone() } },
                }
                if let Some(f) = fund {
                    FundamentalsLine { f }
                }
                section { class: "mb-4 rounded-xl border border-slate-200 bg-white p-4",
                    h2 { class: "mb-2 text-sm font-semibold text-slate-800", "Earnings" }
                    match earnings() {
                        None => rsx! { p { class: "text-sm text-slate-500", "Loading…" } },
                        Some(Err(_)) => rsx! { p { class: "text-sm text-red-800", "Could not load earnings. This is unknown, not none." } },
                        Some(Ok(v)) if v.rows.is_empty() && v.surprises.is_empty() => rsx! {
                            p { class: "text-sm text-slate-500", "No reports stored for {sym} yet. The watch reads each stock's earnings once a New York day." }
                        },
                        Some(Ok(v)) => {
                            let next = next_report(&v.rows, &today);
                            let past = past_quarters(&v.rows, &v.surprises);
                            rsx! { EarningsView { next, past } }
                        }
                    }
                }
                div { class: "grid gap-4 lg:grid-cols-2",
                    section { class: "rounded-xl border border-slate-200 bg-white p-4",
                        h2 { class: "mb-2 text-sm font-semibold text-slate-800", "Events" }
                        match events() {
                            None => rsx! { p { class: "text-sm text-slate-500", "Loading…" } },
                            Some(Err(_)) => rsx! { p { class: "text-sm text-red-800", "Could not load events." } },
                            Some(Ok(v)) if v.events.is_empty() => rsx! { p { class: "text-sm text-slate-500", "No events for {sym}." } },
                            Some(Ok(v)) => rsx! {
                                ul { class: "divide-y divide-slate-100",
                                    for (i, item) in group_events(&v.events).into_iter().enumerate() {
                                        match item {
                                            EventItem::One(e) => rsx! { EventRow { key: "e{e.id}", event: e, now } },
                                            EventItem::Group { severity, pattern, events } => rsx! {
                                                EventGroup { key: "g{i}", severity, pattern, events, now }
                                            },
                                        }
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
                            Some(Ok(v)) if v.items.is_empty() => rsx! { p { class: "text-sm text-slate-500", "No news for {sym}." } },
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
fn RowStats(row: BoardRow) -> Element {
    let r = row;
    let cell = |label: &'static str, value: String, class: &'static str| (label, value, class);
    let cells = [
        cell("5 days", pct(r.change_5d_pct), sign_class(r.change_5d_pct)),
        cell(
            "20 days",
            pct(r.change_20d_pct),
            sign_class(r.change_20d_pct),
        ),
        cell(
            "ATR (14)",
            r.atr_pct
                .map(|a| format!("{a}% of price"))
                .unwrap_or_else(|| "—".into()),
            "text-slate-800",
        ),
        cell(
            "Volume vs pace",
            r.rel_volume
                .map(|v| format!("{v}x"))
                .unwrap_or_else(|| "—".into()),
            "text-slate-800",
        ),
        cell(
            "Prior close",
            r.prev_close.map(price).unwrap_or_else(|| "—".into()),
            "text-slate-800",
        ),
    ];
    rsx! {
        div { class: "mb-4 grid grid-cols-2 gap-3 rounded-xl border border-slate-200 bg-white p-4 sm:grid-cols-5",
            for (label, value, class) in cells {
                div { key: "{label}",
                    div { class: "text-xs text-slate-500", "{label}" }
                    div { class: "font-mono text-sm {class}", "{value}" }
                }
            }
        }
    }
}

#[component]
fn FundamentalsLine(f: WatchFundamentals) -> Element {
    let p = |d: Option<Decimal>| {
        d.map(|d| format!("{}%", d.round_dp(1)))
            .unwrap_or_else(|| "—".into())
    };
    let x = |d: Option<Decimal>| {
        d.map(|d| format!("{}x", d.round_dp(1)))
            .unwrap_or_else(|| "—".into())
    };
    let peg = crate::screens::watch::multiple(f.forward_peg, "");
    rsx! {
        p { class: "mb-4 font-mono text-xs text-slate-600",
            "Revenue growth {p(f.revenue_growth_ttm_yoy)} TTM YoY · gross margin {p(f.gross_margin_ttm)} · operating {p(f.operating_margin_ttm)} · P/E {x(f.pe_ttm)} · fwd P/E {x(f.forward_pe)} · fwd PEG {peg} · P/S {x(f.ps_ttm)} · Finnhub, as of {f.as_of}"
        }
    }
}

#[component]
fn EarningsView(next: Option<WatchEarnings>, past: Vec<PastQuarter>) -> Element {
    let surprise = |a: Option<Decimal>, e: Option<Decimal>| {
        surprise_pct(a, e)
            .map(|s| {
                if s.is_sign_negative() {
                    format!("{s}%")
                } else {
                    format!("+{s}%")
                }
            })
            .unwrap_or_else(|| "—".into())
    };
    rsx! {
        match next {
            Some(n) => rsx! {
                p { class: "mb-3 text-sm text-slate-800",
                    span { class: "font-semibold", "Next report: {n.date}, {report_when(&n.time)}" }
                    " · EPS estimate {opt(n.eps_estimate)} · revenue estimate {dollars(n.revenue_estimate)}"
                }
            },
            None => rsx! {
                p { class: "mb-3 text-sm text-slate-500", "No upcoming report in the stored calendar." }
            },
        }
        if !past.is_empty() {
            div { class: "overflow-x-auto",
                table { class: "w-full text-sm",
                    thead { class: "text-left text-xs uppercase tracking-wide text-slate-500",
                        tr {
                            th { class: "py-1 pr-3", "Quarter" }
                            th { class: "py-1 pr-3", "Reported" }
                            th { class: "py-1 pr-3 text-right", "EPS est." }
                            th { class: "py-1 pr-3 text-right", "EPS actual" }
                            th { class: "py-1 pr-3 text-right", "Surprise" }
                            th { class: "py-1 pr-3 text-right", "Revenue est." }
                            th { class: "py-1 pr-3 text-right", "Revenue actual" }
                            th { class: "py-1 text-right", "Surprise" }
                        }
                    }
                    tbody { class: "divide-y divide-slate-100 font-mono",
                        for q in past {
                            tr { key: "{q.fiscal_year}-{q.fiscal_quarter}",
                                td { class: "py-1 pr-3", "FY{q.fiscal_year} Q{q.fiscal_quarter}" }
                                td { class: "py-1 pr-3",
                                    match (q.date.as_deref(), q.time.as_deref()) {
                                        (Some(d), Some(t)) => rsx! { "{d} " span { class: "font-sans text-xs text-slate-500", "{report_when(t)}" } },
                                        _ => rsx! { span { class: "font-sans text-xs text-slate-500", "—" } },
                                    }
                                }
                                td { class: "py-1 pr-3 text-right", "{opt(q.eps_estimate)}" }
                                td { class: "py-1 pr-3 text-right", "{opt(q.eps_actual)}" }
                                td { class: "py-1 pr-3 text-right {sign_class(surprise_pct(q.eps_actual, q.eps_estimate))}", "{surprise(q.eps_actual, q.eps_estimate)}" }
                                td { class: "py-1 pr-3 text-right", "{dollars(q.revenue_estimate)}" }
                                td { class: "py-1 pr-3 text-right", "{dollars(q.revenue_actual)}" }
                                td { class: "py-1 text-right {sign_class(surprise_pct(q.revenue_actual, q.revenue_estimate))}", "{surprise(q.revenue_actual, q.revenue_estimate)}" }
                            }
                        }
                    }
                }
            }
        }
        p { class: "mt-2 text-[11px] text-slate-500", "Finnhub: EPS for the last four fiscal quarters; the report date and revenue only for reports in its calendar (about the last month). Surprise is actual against estimate." }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn e(date: &str, actual: Option<Decimal>) -> WatchEarnings {
        WatchEarnings {
            symbol: "MU".into(),
            date: date.into(),
            time: "after_close".into(),
            eps_estimate: Some(dec!(4)),
            eps_actual: actual,
            revenue_estimate: None,
            revenue_actual: None,
            fiscal_quarter: None,
            fiscal_year: None,
        }
    }

    #[test]
    fn the_next_report_is_the_soonest_not_out() {
        let rows = [
            e("2026-09-23", Some(dec!(4.4))),
            e("2026-12-17", None),
            e("2027-03-20", None),
            e("2026-12-01", None), // past and never filled: not next
        ];
        assert_eq!(next_report(&rows, "2026-12-16").unwrap().date, "2026-12-17");
        assert_eq!(next_report(&rows, "2026-12-18").unwrap().date, "2027-03-20");
    }

    #[test]
    fn past_quarters_join_eps_history_to_the_calendar() {
        let s = |fy, fq, est, act| WatchEpsSurprise {
            symbol: "NVDA".into(),
            fiscal_year: fy,
            fiscal_quarter: fq,
            period: "2026-12-31".into(),
            eps_estimate: Some(est),
            eps_actual: Some(act),
        };
        let mut reported = e("2026-11-17", Some(dec!(2.68)));
        reported.fiscal_year = Some(2027);
        reported.fiscal_quarter = Some(3);
        reported.revenue_estimate = Some(dec!(111294878734));
        reported.revenue_actual = Some(dec!(115844000000));
        let past = past_quarters(
            &[reported],
            &[
                s(2027, 3, dec!(2.5252), dec!(2.68)),
                s(2027, 2, dec!(2.1384), dec!(2.22)),
            ],
        );
        assert_eq!(past.len(), 2);
        assert_eq!((past[0].fiscal_year, past[0].fiscal_quarter), (2027, 3));
        assert_eq!(past[0].date.as_deref(), Some("2026-11-17"));
        assert_eq!(past[0].revenue_actual, Some(dec!(115844000000)));
        assert_eq!(past[1].date, None, "older than the calendar reaches");
        assert_eq!(past[1].eps_actual, Some(dec!(2.22)));
    }

    #[test]
    fn the_route_parses_to_this_screen() {
        use crate::app::Route;
        let r: Route = "/watch/NVDA".parse().unwrap();
        assert_eq!(
            r,
            Route::WatchSymbol {
                symbol: "NVDA".into()
            }
        );
        let r: Route = "/watch".parse().unwrap();
        assert_eq!(r, Route::Watch {});
    }

    #[test]
    fn surprise_and_dollars_read_plainly() {
        assert_eq!(
            surprise_pct(Some(dec!(4.4)), Some(dec!(4))),
            Some(dec!(10.0))
        );
        assert_eq!(surprise_pct(Some(dec!(1)), Some(dec!(0))), None);
        assert_eq!(
            surprise_pct(Some(dec!(-0.5)), Some(dec!(-1))),
            Some(dec!(50.0))
        );
        assert_eq!(dollars(Some(dec!(8_710_000_000))), "$8.71B");
        assert_eq!(dollars(Some(dec!(456_700_000))), "$456.7M");
        assert_eq!(dollars(None), "—");
    }
}
