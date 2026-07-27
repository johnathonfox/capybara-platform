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
use trading_charts_dioxus::data::{Candlestick, UTCTimestamp};
use trading_charts_dioxus::series::candlesticks::CandleStickSeries;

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
