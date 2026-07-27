//! Build the live-forming 1m candle from quote mids. Pure + deterministic.
use crate::ws::protocol::{effective_mid, QuoteUpdate};
use rust_decimal::Decimal;

const NS_PER_MIN: i64 = 60_000_000_000;

#[derive(Debug, Clone, PartialEq)]
pub struct LiveCandle {
    pub bucket_start_ns: i64,
    pub open: Decimal,
    pub high: Decimal,
    pub low: Decimal,
    pub close: Decimal,
}

fn bucket(ts_ns: i64) -> i64 {
    ts_ns - ts_ns.rem_euclid(NS_PER_MIN)
}

/// Fold a quote into the live candle. A quote in a NEW 1m bucket starts a fresh
/// candle; within the same bucket it updates high/low/close. Ignores quotes with
/// no resolvable mid. Returns the (possibly new) candle.
pub fn fold_quote_into_candle(cur: Option<LiveCandle>, q: &QuoteUpdate) -> Option<LiveCandle> {
    let mid = effective_mid(q)?;
    let b = bucket(q.ts_ns);
    match cur {
        Some(c) if c.bucket_start_ns == b => Some(LiveCandle {
            high: c.high.max(mid),
            low: c.low.min(mid),
            close: mid,
            ..c
        }),
        _ => Some(LiveCandle {
            bucket_start_ns: b,
            open: mid,
            high: mid,
            low: mid,
            close: mid,
        }),
    }
}

/// Converts a live candle into the chart's `Candle` render type. `ts_ns` stays
/// nanoseconds here (matching `components::chart::Candle::ts_ns` and
/// `BarView::ts_ns` — both are ns bucket-start timestamps); the ms downshift
/// for `trading-charts-dioxus` happens only inside `to_candlestick` at final
/// render, same boundary as `candle_from_strings`. The `Decimal -> f64`
/// conversion happens here (via `to_string()` + `candle_from_strings`) --
/// this is the one place money is allowed to become a float, matching the
/// existing chart-boundary convention (see `components::chart` module doc).
pub fn live_candle_to_chart_candle(c: &LiveCandle) -> Option<crate::components::chart::Candle> {
    crate::components::chart::candle_from_strings(
        c.bucket_start_ns,
        &c.open.to_string(),
        &c.high.to_string(),
        &c.low.to_string(),
        &c.close.to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(mid: &str, ts: i64) -> QuoteUpdate {
        QuoteUpdate {
            instrument_id: "X".into(),
            bid_px: "".into(),
            ask_px: "".into(),
            mid: mid.into(),
            bid_sz: "".into(),
            ask_sz: "".into(),
            ts_ns: ts,
        }
    }
    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    #[test]
    fn first_quote_sets_open() {
        let c = fold_quote_into_candle(None, &q("100", 5)).unwrap();
        assert_eq!(c.open, d("100"));
        assert_eq!(c.close, d("100"));
    }

    #[test]
    fn same_bucket_tracks_high_low_close() {
        let c = fold_quote_into_candle(None, &q("100", 1_000));
        let c = fold_quote_into_candle(c, &q("110", 2_000));
        let c = fold_quote_into_candle(c, &q("90", 3_000)).unwrap();
        assert_eq!(c.open, d("100"));
        assert_eq!(c.high, d("110"));
        assert_eq!(c.low, d("90"));
        assert_eq!(c.close, d("90"));
    }

    #[test]
    fn new_bucket_starts_fresh_candle() {
        let c = fold_quote_into_candle(None, &q("100", 1));
        let c = fold_quote_into_candle(c, &q("200", NS_PER_MIN + 1)).unwrap();
        assert_eq!(c.open, d("200"));
        assert_eq!(c.high, d("200"));
    }

    #[test]
    fn ignores_quote_with_no_resolvable_mid() {
        let c = fold_quote_into_candle(None, &q("", 1));
        assert_eq!(c, None);
    }

    #[test]
    fn live_candle_to_chart_candle_converts_decimal_to_f64_at_boundary() {
        let c = LiveCandle {
            bucket_start_ns: 60_000_000_000,
            open: d("100.50"),
            high: d("101.25"),
            low: d("99.75"),
            close: d("100.90"),
        };
        let candle = live_candle_to_chart_candle(&c).expect("valid live candle should convert");
        assert_eq!(candle.ts_ns, 60_000_000_000);
        assert_eq!(candle.open, 100.50);
        assert_eq!(candle.high, 101.25);
        assert_eq!(candle.low, 99.75);
        assert_eq!(candle.close, 100.90);
    }
}
