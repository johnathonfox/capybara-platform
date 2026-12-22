//! The index watch's price panel (operator 2026-12-01: "add a chart to the
//! index watch that shows the current pricing action/candlesticks and also
//! vwap information for icesemi and soxl"). Alpaca does not serve the ICE
//! Semiconductor Index, so SOXX, the fund that tracks it, stands in ("we can
//! do soxx and soxl, it's close enough").
//!
//! **For the operator's eyes only.** These prices reach no score, sweep,
//! brief or grade: DECISIONS 45 has every input come from the constituents.
//! Money stays a decimal string until the chart's own `f64` boundary.

use std::str::FromStr;

use dioxus::prelude::*;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;

use crate::api::{VwapPoint, WatchChartView};
use crate::components::chart::CandleVwapChart;
use crate::components::ui::use_tick;
use crate::screens::dashboard::{bars_to_candles, roll_up};

/// Candle widths the panel offers, in minutes.
pub const WIDTHS: [i64; 2] = [1, 5];
/// Candle widths for SOXL's day at the top of the page (operator
/// 2026-12-07: five-minute bars by default, one and fifteen beside them).
pub const DAY_WIDTHS: [i64; 3] = [1, 5, 15];
pub const DAY_DEFAULT_WIDTH: i64 = 5;

/// The VWAP line at a candle width: one point per candle, the running VWAP
/// as of that candle's last minute, stamped with the candle's start so it
/// lines up with the candle. At one minute, the points as they are.
pub fn vwap_at_width(points: &[VwapPoint], minutes: i64) -> Vec<(i64, f64)> {
    let width = minutes.max(1) * 60 * 1_000_000_000;
    let mut out: Vec<(i64, f64)> = Vec::new();
    for p in points {
        let Some(v) = Decimal::from_str(&p.vwap).ok().and_then(|d| d.to_f64()) else {
            continue;
        };
        let bucket = p.ts_ns.div_euclid(width) * width;
        match out.last_mut() {
            Some(last) if last.0 == bucket => last.1 = v,
            _ => out.push((bucket, v)),
        }
    }
    out
}

/// The panel's figures for one chart: the last price, its change from the
/// previous session's close, the VWAP, and the last price against the VWAP.
#[derive(Debug, Clone, PartialEq)]
pub struct Figures {
    pub last: Option<Decimal>,
    /// The close the change is from: the trading day's prior session.
    pub prev: Option<Decimal>,
    pub change_pct: Option<Decimal>,
    pub vwap: Option<Decimal>,
    pub vs_vwap_pct: Option<Decimal>,
}

pub fn figures(v: &WatchChartView) -> Figures {
    let dec = |s: &str| Decimal::from_str(s).ok();
    let last = v.bars.last().and_then(|b| dec(&b.close));
    let prev = v.prev_close.as_deref().and_then(dec);
    let vwap = v.vwap.last().and_then(|p| dec(&p.vwap));
    let pct = |a: Option<Decimal>, b: Option<Decimal>| match (a, b) {
        (Some(a), Some(b)) if !b.is_zero() => {
            Some(((a - b) / b * Decimal::ONE_HUNDRED).round_dp(2))
        }
        _ => None,
    };
    Figures {
        last,
        prev,
        change_pct: pct(last, prev),
        vwap,
        vs_vwap_pct: pct(last, vwap),
    }
}

#[component]
pub fn PriceCharts() -> Element {
    let mut soxx = use_resource(|| crate::api::watch_chart("SOXX.US".to_string()));
    let mut soxl = use_resource(|| crate::api::watch_chart("SOXL.US".to_string()));
    let mut width = use_signal(|| 1_i64);
    let tick = use_tick(60_000);
    let mut first = use_signal(|| true);
    use_effect(move || {
        let _ = tick();
        if *first.peek() {
            first.set(false);
            return;
        }
        soxx.restart();
        soxl.restart();
    });

    rsx! {
        section { class: "mb-6 rounded-xl border border-slate-200 bg-white p-4",
            div { class: "mb-2 flex flex-wrap items-center gap-3",
                h2 { class: "text-sm font-semibold text-slate-800", "Price" }
                crate::components::ui::DisplayOnly { why: "These prices feed no score, sweep, brief or grade.".to_string() }
                div { role: "group", "aria-label": "Candle width", class: "flex gap-1 rounded-md bg-slate-100 p-0.5",
                    for m in WIDTHS {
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
            }
            div { class: "grid grid-cols-1 gap-4 lg:grid-cols-2",
                ChartCard {
                    title: "ICE Semi (SOXX)",
                    note: "SOXX tracks the ICE Semiconductor Index, which Alpaca does not serve.",
                    view: soxx().map(|r| r.map_err(|e| e.to_string())),
                    minutes: width(),
                }
                ChartCard {
                    title: "SOXL",
                    note: "3x the index's move since the last close; the 3x resets daily.",
                    view: soxl().map(|r| r.map_err(|e| e.to_string())),
                    minutes: width(),
                }
            }
            p { class: "mt-2 text-xs text-slate-500",
                "1m bars, pre-market and after-hours included; VWAP is the regular session's from 09:30 ET, priced at each bar's (high + low + close) / 3. Refreshes every minute."
            }
        }
    }
}

/// SOXL's trading day for the card at the top of the page: its 1m bars
/// across every hour it trades, rolled to `minutes`, with the regular
/// session's VWAP, re-read every minute. Display only (DECISIONS 45).
#[component]
pub fn SoxlDay(minutes: i64) -> Element {
    let mut view = use_resource(|| crate::api::watch_chart("SOXL.US".to_string()));
    let tick = use_tick(60_000);
    let mut first = use_signal(|| true);
    use_effect(move || {
        let _ = tick();
        if *first.peek() {
            first.set(false);
            return;
        }
        view.restart();
    });
    match view() {
        None => rsx! {
            div { class: "flex h-56 w-full items-center justify-center rounded-lg border border-slate-200 bg-slate-50 text-sm text-slate-400",
                "Loading chart…"
            }
        },
        Some(Err(_)) => rsx! {
            div { class: "rounded-md bg-red-50 p-4 text-sm text-red-700",
                "Could not load today's chart. This is unknown, not flat."
            }
        },
        Some(Ok(v)) => {
            let candles = roll_up(&bars_to_candles(v.bars.clone()), minutes);
            let vwap = vwap_at_width(&v.vwap, minutes);
            let session = v.session.clone().unwrap_or_else(|| "no session".into());
            rsx! {
                div { class: "min-w-0",
                    div { class: "mb-1 font-mono text-xs text-slate-500", "Trading day {session}" }
                    CandleVwapChart { candles, vwap }
                }
            }
        }
    }
}

#[component]
fn ChartCard(
    title: String,
    note: String,
    view: Option<Result<WatchChartView, String>>,
    minutes: i64,
) -> Element {
    let body = match view {
        None => rsx! {
            div { class: "flex h-72 w-full items-center justify-center rounded-lg border border-slate-200 bg-slate-50 text-slate-500",
                "Loading chart…"
            }
        },
        Some(Err(_)) => rsx! {
            div { class: "rounded-md bg-red-50 p-4 text-sm text-red-700",
                "Could not load the chart. This is unknown, not flat."
            }
        },
        Some(Ok(v)) => {
            let f = figures(&v);
            let candles = roll_up(&bars_to_candles(v.bars.clone()), minutes);
            let vwap = vwap_at_width(&v.vwap, minutes);
            let show = |d: Option<Decimal>| d.map(|d| d.to_string()).unwrap_or_else(|| "—".into());
            let signed = |d: Option<Decimal>| {
                d.map(|d| {
                    if d.is_sign_negative() {
                        format!("{d}%")
                    } else {
                        format!("+{d}%")
                    }
                })
                .unwrap_or_else(|| "—".into())
            };
            let session = v.session.clone().unwrap_or_else(|| "no session".into());
            rsx! {
                div { class: "mb-2 flex flex-wrap gap-x-4 gap-y-1 font-mono text-xs text-slate-700",
                    span { "Session {session}" }
                    span { title: "The newest 1-minute bar's close; the price at the top is the last trade", "Last 1m close {show(f.last)}" }
                    span { class: crate::screens::watch::sign_class(f.change_pct),
                        "{signed(f.change_pct)} vs prior close"
                        if let Some(p) = f.prev { " {p}" }
                    }
                    if f.vwap.is_some() {
                        span { "VWAP {show(f.vwap)}" }
                        span { class: crate::screens::watch::sign_class(f.vs_vwap_pct), "{signed(f.vs_vwap_pct)} vs VWAP" }
                    } else {
                        span { class: "text-slate-500", "VWAP: regular session only (from 09:30 ET)" }
                    }
                }
                CandleVwapChart { candles, vwap }
            }
        }
    };
    // min-w-0: a grid item is otherwise as wide as its content, and the
    // chart's canvas keeps the width it was drawn at, so a narrowing window
    // never shrinks the card and the page scrolls sideways.
    rsx! {
        div { class: "min-w-0",
            div { class: "mb-1 flex items-baseline gap-2",
                h3 { class: "text-sm font-semibold text-slate-900", "{title}" }
                span { class: "text-xs text-slate-500", "{note}" }
            }
            {body}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::BarView;

    fn p(ts_min: i64, v: &str) -> VwapPoint {
        VwapPoint {
            ts_ns: ts_min * 60_000_000_000,
            vwap: v.into(),
        }
    }

    #[test]
    fn a_wider_candle_takes_the_vwap_as_of_its_last_minute() {
        let pts = [p(0, "10"), p(1, "10.5"), p(4, "11"), p(5, "12")];
        assert_eq!(
            vwap_at_width(&pts, 5),
            vec![(0, 11.0), (300_000_000_000, 12.0)]
        );
        assert_eq!(vwap_at_width(&pts, 1).len(), 4);
    }

    fn view(closes: &[&str], prev: Option<&str>, vwap: Option<&str>) -> WatchChartView {
        WatchChartView {
            instrument_id: "SOXL.US".into(),
            session: Some("2026-12-01".into()),
            bars: closes
                .iter()
                .enumerate()
                .map(|(i, c)| BarView {
                    ts_ns: i as i64,
                    open: c.to_string(),
                    high: c.to_string(),
                    low: c.to_string(),
                    close: c.to_string(),
                    volume: "1".into(),
                })
                .collect(),
            vwap: vwap.map(|v| vec![p(0, v)]).unwrap_or_default(),
            prev_close: prev.map(String::from),
        }
    }

    #[test]
    fn figures_against_the_prior_close_and_the_vwap() {
        let f = figures(&view(&["40", "42"], Some("40"), Some("44")));
        assert_eq!(f.last, Some(Decimal::from(42)));
        assert_eq!(f.change_pct.unwrap().to_string(), "5.00");
        assert_eq!(f.vs_vwap_pct.unwrap().to_string(), "-4.55");
    }

    #[test]
    fn missing_inputs_read_as_unknown() {
        let f = figures(&view(&[], None, None));
        assert_eq!(
            f,
            Figures {
                last: None,
                prev: None,
                change_pct: None,
                vwap: None,
                vs_vwap_pct: None
            }
        );
    }
}
