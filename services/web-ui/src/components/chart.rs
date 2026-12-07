//! Candlestick chart component wrapping `trading-charts-dioxus` (Task 1
//! spike + adopt, SP2 dashboard plan). GO decision recorded in
//! `.superpowers/sdd/2026-07-27-sp2-dashboard/task-1-report.md`: the crate
//! compiles under Dioxus 0.7.9 for both the native/server target and
//! `wasm32-unknown-unknown`.
//!
//! `Candle` holds chart-render values (`f64`). SOURCE prices are decimal
//! strings everywhere else in the app (per repo rule "money is never a
//! float"); conversion to `f64` happens only at this boundary, via
//! [`candle_from_strings`] -- a chart is a visual, not a ledger.

use dioxus::prelude::*;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use std::str::FromStr;
use trading_charts_dioxus::chart::Chart;
use trading_charts_dioxus::data::ValueData;
use trading_charts_dioxus::data::{Candlestick, HistogramData, UTCTimestamp};
use trading_charts_dioxus::panel::ChartPanel;
use trading_charts_dioxus::series::candlesticks::CandleStickSeries;
use trading_charts_dioxus::series::histograms::HistogramSeries;
use trading_charts_dioxus::series::lines::{LineSeries, LineSeriesOptions};

/// One OHLC candle for rendering. `ts_ns` is nanoseconds since the epoch,
/// matching the repo-wide `ts_event_ns` convention; `open`/`high`/`low`/
/// `close` are chart-render `f64` values.
#[derive(Clone, Debug, PartialEq)]
pub struct Candle {
    pub ts_ns: i64,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
}

/// Parses decimal-string OHLC fields (the wire/ledger representation used
/// everywhere else in the app) into a chart [`Candle`]. Returns `None` on
/// any unparseable field -- never panics.
pub fn candle_from_strings(
    ts_ns: i64,
    open: &str,
    high: &str,
    low: &str,
    close: &str,
) -> Option<Candle> {
    let open = Decimal::from_str(open).ok()?.to_f64()?;
    let high = Decimal::from_str(high).ok()?.to_f64()?;
    let low = Decimal::from_str(low).ok()?.to_f64()?;
    let close = Decimal::from_str(close).ok()?.to_f64()?;

    Some(Candle {
        ts_ns,
        open,
        high,
        low,
        close,
    })
}

/// Converts a `Candle` into the `trading-charts-core` wire type. `ts_ns` is
/// nanoseconds; `UTCTimestamp::from_value` expects seconds or milliseconds
/// (it auto-detects by magnitude), so nanoseconds are downshifted to
/// milliseconds first. Falls back to "now" only if the timestamp is
/// otherwise out of chrono's representable range (never panics).
fn to_candlestick(candle: &Candle) -> Candlestick {
    let ts_ms = candle.ts_ns / 1_000_000;
    let time = UTCTimestamp::from_value(ts_ms).unwrap_or_default();

    Candlestick::new(time, candle.open, candle.high, candle.low, candle.close)
}

/// Appends `live` (the still-forming candle from the quote-mid stream, Task
/// 4) to `history` (closed 1m bars from Timescale, Task 2). Both use the same
/// `ts_ns` bucket-start convention (`BarView::ts_ns` / `LiveCandle::bucket_start_ns`
/// both nanoseconds), so no unit conversion is needed here -- the ms
/// downshift for the chart library happens later, only inside
/// `to_candlestick`.
///
/// `None` live leaves `history` unchanged. A `Some` live whose `ts_ns` is
/// newer than the last historical bar is appended. A `Some` live that shares
/// the newest historical bar's bucket (the in-progress candle for a bucket
/// Timescale has already flushed a partial/earlier snapshot of) SUPERSEDES
/// it -- replaced, not duplicated, so the chart never shows two bars for one
/// bucket.
pub fn merge_history_and_live(history: Vec<Candle>, live: Option<Candle>) -> Vec<Candle> {
    let Some(live) = live else {
        return history;
    };

    let mut merged = history;
    match merged.last() {
        Some(last) if last.ts_ns == live.ts_ns => {
            let idx = merged.len() - 1;
            merged[idx] = live;
        }
        _ => merged.push(live),
    }
    merged
}

/// Renders a candlestick chart for `candles`. Empty input renders a
/// Tailwind "no data" placeholder instead of an empty chart shell.
#[component]
pub fn CandleChart(candles: Vec<Candle>) -> Element {
    if candles.is_empty() {
        return rsx! {
            div { class: "flex h-80 w-full items-center justify-center rounded-lg border border-slate-200 bg-slate-50 text-slate-400",
                "No data"
            }
        };
    }

    let data: Vec<Candlestick> = candles.iter().map(to_candlestick).collect();

    rsx! {
        Chart { class: "h-80 w-full rounded-lg border border-slate-200 bg-white",
            CandleStickSeries { data, markers: vec![] }
        }
    }
}

/// One period's volume for the volume pane, coloured by the candle's
/// direction. A chart-render value, like [`Candle`].
#[derive(Clone, Debug, PartialEq)]
pub struct VolumeBar {
    pub ts_ns: i64,
    pub volume: f64,
    /// Closed at or above its open.
    pub up: bool,
}

/// Parses a decimal-string volume and the period's open and close into a
/// [`VolumeBar`]. `None` on any unparseable field.
pub fn volume_from_strings(ts_ns: i64, volume: &str, open: &str, close: &str) -> Option<VolumeBar> {
    let volume = Decimal::from_str(volume).ok()?.to_f64()?;
    let up = Decimal::from_str(close).ok()? >= Decimal::from_str(open).ok()?;
    Some(VolumeBar { ts_ns, volume, up })
}

fn to_histogram(v: &VolumeBar) -> HistogramData {
    let time = UTCTimestamp::from_value(v.ts_ns / 1_000_000).unwrap_or_default();
    let color = if v.up {
        "rgba(16, 185, 129, 0.5)"
    } else {
        "rgba(239, 68, 68, 0.5)"
    };
    HistogramData::new(time, v.volume).with_color(color.to_string())
}

/// Daily candles over a volume pane, for the idea screen. Each series sits
/// in its own panel, the candles first, so the volume never shares the price
/// scale. Empty input renders the same "No data" placeholder as
/// [`CandleChart`].
///
/// Drawn in the browser only. The chart's JS bindings panic off wasm, so a
/// server render (or a host test) gets a placeholder rather than a crashed
/// page. Today the idea screen's data arrives through `use_resource` and
/// never renders on the server; this keeps that true by construction.
#[component]
pub fn DailyChart(candles: Vec<Candle>, volumes: Vec<VolumeBar>) -> Element {
    if candles.is_empty() {
        return rsx! {
            div { class: "flex h-80 w-full items-center justify-center rounded-lg border border-slate-200 bg-slate-50 text-slate-400",
                "No data"
            }
        };
    }
    if cfg!(not(target_arch = "wasm32")) {
        return rsx! {
            div { class: "flex h-96 w-full items-center justify-center rounded-lg border border-slate-200 bg-slate-50 text-slate-400",
                "Loading chart…"
            }
        };
    }
    let data: Vec<Candlestick> = candles.iter().map(to_candlestick).collect();
    let vols: Vec<HistogramData> = volumes.iter().map(to_histogram).collect();

    rsx! {
        Chart { class: "h-96 w-full rounded-lg border border-slate-200 bg-white",
            ChartPanel {
                CandleStickSeries { data, markers: vec![] }
            }
            ChartPanel {
                HistogramSeries { data: vols, markers: vec![] }
            }
        }
    }
}

/// The index watch chart's options: a transparent background and grey
/// text and grid, so it reads on the light and the dark theme alike; sized
/// to its container and following it; minute times on the axis.
pub fn watch_chart_options() -> trading_charts_dioxus::data::options::ChartOptions {
    use trading_charts_dioxus::data::options::background::Background;
    use trading_charts_dioxus::data::options::grid::{GridLineOptions, GridOptions};
    use trading_charts_dioxus::data::options::layout::LayoutOptions;
    use trading_charts_dioxus::data::options::{ChartOptions, PriceScaleOptions, TimeScaleOptions};
    let line = || GridLineOptions::new().with_color("rgba(135, 144, 160, 0.12)".to_string());
    ChartOptions::new()
        .with_auto_size(true)
        // The crate's default shows the left scale, which the chart's own
        // default does not: nothing is drawn against it.
        .with_left_price_scale(PriceScaleOptions::new().with_visible(false))
        .with_layout(
            LayoutOptions::new()
                .with_background(Background::new_solid_color("rgba(0, 0, 0, 0)".to_string()))
                .with_text_color("#8790a0".to_string())
                .with_font_family(
                    "'IBM Plex Sans', ui-sans-serif, system-ui, sans-serif".to_string(),
                ),
        )
        .with_grid(
            GridOptions::new()
                .with_vert_lines(line())
                .with_horz_lines(line()),
        )
        .with_time_scale(
            TimeScaleOptions::new()
                .with_time_visible(true)
                .with_seconds_visible(false)
                .with_border_color("rgba(135, 144, 160, 0.3)".to_string()),
        )
}

/// Candles with a VWAP line over them, on one price scale, for the index
/// watch's price panel. `vwap` is `(ts_ns, value)`, a chart-render value
/// like [`Candle`]. Drawn in the browser only, as [`DailyChart`] is.
///
/// The axis reads New York time: the chart labels in UTC and takes no time
/// zone, so every point is moved onto Eastern wall time first
/// ([`crate::components::ui::et_wall_ns`]). The page's wheel scrolls the
/// page over it (the wrapper's `data-wheel-guard`, see
/// [`WHEEL_GUARD_JS`]); Ctrl and the wheel zoom it, and dragging pans it.
#[component]
pub fn CandleVwapChart(candles: Vec<Candle>, vwap: Vec<(i64, f64)>) -> Element {
    // Before any early return: a hook's place must not depend on the data.
    use_effect(|| {
        if cfg!(target_arch = "wasm32") {
            dioxus::document::eval(WHEEL_GUARD_JS);
        }
    });
    if candles.is_empty() {
        return rsx! {
            div { class: "flex h-64 w-full items-center justify-center rounded-lg border border-slate-200 bg-slate-50 text-slate-400",
                "No bars for this session yet"
            }
        };
    }
    if cfg!(not(target_arch = "wasm32")) {
        return rsx! {
            div { class: "flex h-64 w-full items-center justify-center rounded-lg border border-slate-200 bg-slate-50 text-slate-400",
                "Loading chart…"
            }
        };
    }
    use crate::components::ui::et_wall_ns;
    let data: Vec<Candlestick> = candles
        .iter()
        .map(|c| {
            to_candlestick(&Candle {
                ts_ns: et_wall_ns(c.ts_ns),
                ..c.clone()
            })
        })
        .collect();
    let line: Vec<ValueData> = vwap
        .iter()
        .map(|(ts, v)| {
            ValueData::new(
                UTCTimestamp::from_value(et_wall_ns(*ts) / 1_000_000).unwrap_or_default(),
                *v,
            )
        })
        .collect();
    let options = LineSeriesOptions::new()
        .with_title("VWAP".to_string())
        .with_color("#7c3aed".to_string());
    rsx! {
        div { "data-wheel-guard": "true", title: "Drag to pan; Ctrl and the wheel to zoom",
            Chart {
                class: "h-64 w-full rounded-lg border border-slate-200",
                options: Some(watch_chart_options()),
                CandleStickSeries { data, markers: vec![] }
                LineSeries { data: line, markers: vec![], options: Some(options) }
            }
        }
    }
}

/// One line over a chart: its title, its colour, and `(ts_ns, value)`
/// points (chart-render values, as [`Candle`]).
pub type ChartLine = (String, String, Vec<(i64, f64)>);

/// [`watch_chart_options`] for daily bars: dates on the axis, no clock.
pub fn trend_chart_options() -> trading_charts_dioxus::data::options::ChartOptions {
    use trading_charts_dioxus::data::options::TimeScaleOptions;
    watch_chart_options().with_time_scale(
        TimeScaleOptions::new()
            .with_time_visible(false)
            .with_border_color("rgba(135, 144, 160, 0.3)".to_string()),
    )
}

/// Daily candles with moving-average lines over them, for the fund's trend
/// at the top of /watch. Each line is `(title, colour, points)`, points
/// `(ts_ns, value)` at the session's UTC midnight like the candles. Drawn in
/// the browser only, as [`DailyChart`] is, with the page's wheel guarded as
/// in [`CandleVwapChart`].
#[component]
pub fn TrendChart(candles: Vec<Candle>, lines: Vec<ChartLine>) -> Element {
    use_effect(|| {
        if cfg!(target_arch = "wasm32") {
            dioxus::document::eval(WHEEL_GUARD_JS);
        }
    });
    if candles.is_empty() {
        return rsx! {
            div { class: "flex h-56 w-full items-center justify-center rounded-lg border border-slate-200 bg-slate-50 text-sm text-slate-400",
                "No daily bars yet"
            }
        };
    }
    if cfg!(not(target_arch = "wasm32")) {
        return rsx! {
            div { class: "flex h-56 w-full items-center justify-center rounded-lg border border-slate-200 bg-slate-50 text-sm text-slate-400",
                "Loading chart…"
            }
        };
    }
    let data: Vec<Candlestick> = candles.iter().map(to_candlestick).collect();
    let series: Vec<(Vec<ValueData>, LineSeriesOptions)> = lines
        .iter()
        .map(|(title, colour, pts)| {
            let d = pts
                .iter()
                .map(|(ts, v)| {
                    ValueData::new(
                        UTCTimestamp::from_value(*ts / 1_000_000).unwrap_or_default(),
                        *v,
                    )
                })
                .collect();
            (
                d,
                LineSeriesOptions::new()
                    .with_title(title.clone())
                    .with_color(colour.clone()),
            )
        })
        .collect();
    rsx! {
        div { "data-wheel-guard": "true", title: "Drag to pan; Ctrl and the wheel to zoom",
            Chart {
                class: "h-56 w-full sm:h-64",
                options: Some(trend_chart_options()),
                CandleStickSeries { data, markers: vec![] }
                for (d, o) in series {
                    LineSeries { data: d, markers: vec![], options: Some(o) }
                }
            }
        }
    }
}

/// Installed once per page: a wheel over a `data-wheel-guard` element
/// without Ctrl never reaches the chart inside it, so the page scrolls on.
/// The listener runs in the capture phase on the document, before the
/// chart's own; it stops the event's travel, not its default (the scroll).
pub const WHEEL_GUARD_JS: &str = r#"
if (!window.__wheelGuard) {
  window.__wheelGuard = true;
  document.addEventListener('wheel', (e) => {
    const t = e.target;
    if (!e.ctrlKey && t && t.closest && t.closest('[data-wheel-guard]')) {
      e.stopPropagation();
    }
  }, { capture: true, passive: true });
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_watch_chart_fills_its_box_reads_minutes_and_shows_one_price_scale() {
        let o = serde_json::to_value(watch_chart_options()).unwrap();
        assert_eq!(o["autoSize"], true);
        assert_eq!(o["timeScale"]["timeVisible"], true);
        assert_eq!(o["leftPriceScale"]["visible"], false);
        assert_eq!(o["rightPriceScale"]["visible"], true);
        assert_eq!(o["layout"]["background"]["color"], "rgba(0, 0, 0, 0)");
    }

    #[test]
    fn the_trend_chart_reads_dates_not_minutes() {
        let o = serde_json::to_value(trend_chart_options()).unwrap();
        assert_eq!(o["timeScale"]["timeVisible"], false);
        assert_eq!(o["autoSize"], true);
        assert_eq!(o["leftPriceScale"]["visible"], false);
    }

    #[test]
    fn parses_valid_decimal_strings() {
        let candle = candle_from_strings(
            1_753_500_000_000_000_000,
            "100.50",
            "101.25",
            "99.75",
            "100.90",
        )
        .expect("valid OHLC strings should parse");

        assert_eq!(candle.ts_ns, 1_753_500_000_000_000_000);
        assert_eq!(candle.open, 100.50);
        assert_eq!(candle.high, 101.25);
        assert_eq!(candle.low, 99.75);
        assert_eq!(candle.close, 100.90);
    }

    #[test]
    fn a_volume_bar_is_coloured_by_its_candle() {
        let up = volume_from_strings(1, "1200.5", "10.00", "10.00").unwrap();
        assert_eq!((up.volume, up.up), (1200.5, true));
        let down = volume_from_strings(1, "300", "10.00", "9.99").unwrap();
        assert!(!down.up);
        assert_eq!(volume_from_strings(1, "", "10", "11"), None);
        assert_eq!(volume_from_strings(1, "5", "x", "11"), None);
    }

    #[test]
    fn rejects_unparseable_field_without_panicking() {
        assert_eq!(
            candle_from_strings(0, "not-a-number", "101.25", "99.75", "100.90"),
            None
        );
        assert_eq!(
            candle_from_strings(0, "100.50", "", "99.75", "100.90"),
            None
        );
    }

    fn candle(ts_ns: i64, close: f64) -> Candle {
        Candle {
            ts_ns,
            open: close,
            high: close,
            low: close,
            close,
        }
    }

    #[test]
    fn live_appends_when_newer_than_last_history_bar() {
        let history = vec![
            candle(60_000_000_000, 100.0),
            candle(120_000_000_000, 101.0),
        ];
        let live = candle(180_000_000_000, 102.0);

        let merged = merge_history_and_live(history, Some(live.clone()));

        assert_eq!(merged.len(), 3);
        assert_eq!(merged[2], live);
    }

    #[test]
    fn live_replaces_last_bar_when_same_bucket() {
        let history = vec![
            candle(60_000_000_000, 100.0),
            candle(120_000_000_000, 101.0),
        ];
        let live = candle(120_000_000_000, 105.5); // same bucket as the last historical bar

        let merged = merge_history_and_live(history, Some(live.clone()));

        assert_eq!(merged.len(), 2);
        assert_eq!(merged[1], live);
    }

    #[test]
    fn none_live_leaves_history_unchanged() {
        let history = vec![
            candle(60_000_000_000, 100.0),
            candle(120_000_000_000, 101.0),
        ];

        let merged = merge_history_and_live(history.clone(), None);

        assert_eq!(merged, history);
    }
}
