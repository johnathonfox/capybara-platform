//! Rolls 1m `Bar` rows up to the spec's `schedule.timeframe`: OHLC-combine
//! (open=first, high=max, low=min, close=last, volume=sum) over consecutive
//! fixed-width, epoch-aligned windows keyed off `Bar::ts_ns` (Task 2
//! assumption: no market-calendar/session alignment in v1). NOT
//! `marketdata`'s trade-aggregator — this is bar-to-coarser-bar, a distinct
//! small transform (design doc).

use contracts::spec::Timeframe;
use spec_engine::Bar;

#[allow(dead_code)]
fn bucket_width_ns(timeframe: Timeframe) -> i64 {
    const MINUTE_NS: i64 = 60_000_000_000;
    match timeframe {
        Timeframe::M1 => MINUTE_NS,
        Timeframe::M5 => 5 * MINUTE_NS,
        Timeframe::M15 => 15 * MINUTE_NS,
        Timeframe::H1 => 60 * MINUTE_NS,
        Timeframe::D1 => 24 * 60 * MINUTE_NS,
    }
}

/// Combine consecutive 1m `bars` (assumed sorted ascending by `ts_ns`) into
/// `timeframe`-width OHLC buckets. A bucket's `ts_ns` is its first
/// contributing bar's `ts_ns` (bar-open convention, matching the input). The
/// final bucket is included even if partial — the design doc calls this out
/// explicitly ("partial last bucket").
#[allow(dead_code)]
pub fn roll_up(bars: &[Bar], timeframe: Timeframe) -> Vec<Bar> {
    if timeframe == Timeframe::M1 {
        return bars.to_vec();
    }
    let width = bucket_width_ns(timeframe);
    let mut out: Vec<Bar> = Vec::new();
    let mut current_bucket_start: Option<i64> = None;

    for bar in bars {
        let this_bucket = bar.ts_ns.div_euclid(width) * width;
        if current_bucket_start == Some(this_bucket) {
            let last = out
                .last_mut()
                .expect("current_bucket_start implies out is non-empty");
            last.high = last.high.max(bar.high);
            last.low = last.low.min(bar.low);
            last.close = bar.close;
            last.volume += bar.volume;
        } else {
            current_bucket_start = Some(this_bucket);
            out.push(*bar);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;

    fn bar(ts_ns: i64, o: i64, h: i64, l: i64, c: i64, v: i64) -> Bar {
        Bar {
            open: Decimal::from(o),
            high: Decimal::from(h),
            low: Decimal::from(l),
            close: Decimal::from(c),
            volume: Decimal::from(v),
            ts_ns,
        }
    }

    #[test]
    fn m1_timeframe_is_a_no_op() {
        let bars = vec![bar(0, 1, 2, 0, 1, 10), bar(60_000_000_000, 1, 2, 0, 1, 10)];
        assert_eq!(roll_up(&bars, Timeframe::M1), bars);
    }

    #[test]
    fn rolls_up_six_1m_bars_into_a_full_5m_bucket_plus_a_partial_bucket() {
        let min = 60_000_000_000i64;
        let bars = vec![
            bar(0, 10, 11, 9, 10, 100),
            bar(min, 10, 12, 10, 11, 100),
            bar(2 * min, 11, 13, 11, 12, 100),
            bar(3 * min, 12, 12, 10, 10, 100),
            bar(4 * min, 10, 15, 9, 14, 100), // completes bucket [0, 5m)
            bar(5 * min, 14, 16, 13, 15, 100), // starts a new, partial bucket
        ];

        let rolled = roll_up(&bars, Timeframe::M5);

        assert_eq!(rolled.len(), 2);
        assert_eq!(rolled[0], bar(0, 10, 15, 9, 14, 500));
        assert_eq!(rolled[1], bar(5 * min, 14, 16, 13, 15, 100));
    }

    #[test]
    fn empty_input_rolls_up_to_empty_output() {
        assert_eq!(roll_up(&[], Timeframe::D1), Vec::<Bar>::new());
    }
}
