//! Rolls 1m `Bar` rows up to the spec's `schedule.timeframe`: OHLC-combine
//! (open=first, high=max, low=min, close=last, volume=sum) over consecutive
//! fixed-width, epoch-aligned windows keyed off `Bar::ts_ns`. Lifted out of
//! `tools/backtester` (a binary crate bot-runtime cannot depend on) so both
//! drivers share one roll-up — batch `roll_up` for the backtester's whole-file
//! replay, and a streaming `Roller` for bot-runtime's live bar-by-bar feed.
//! The two MUST agree on identical inputs (this module's own equivalence test).

use contracts::spec::Timeframe;

use crate::Bar;

/// One timeframe bucket's width in nanoseconds.
///
/// Public because `bot-runtime` needs the same number to decide whether a
/// closed bucket is too old to trade on. A second copy of this table there
/// would be a second definition of what "15m" means, drifting silently.
pub fn bucket_width_ns(timeframe: Timeframe) -> i64 {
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
/// contributing bar's `ts_ns`. The final bucket is included even if partial.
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

/// Streaming equivalent of [`roll_up`] for a live bar-by-bar feed: `push`
/// folds `bar` into the current epoch bucket, returning the just-completed
/// bucket `Bar` when `bar` opens a NEW bucket (otherwise `None`); `flush`
/// emits the final, possibly-partial bucket at shutdown.
pub struct Roller {
    timeframe: Timeframe,
    cur: Option<Bar>,
}

impl Roller {
    pub fn new(timeframe: Timeframe) -> Self {
        Self {
            timeframe,
            cur: None,
        }
    }

    pub fn push(&mut self, bar: Bar) -> Option<Bar> {
        if self.timeframe == Timeframe::M1 {
            return Some(bar); // M1 is a pass-through, matching roll_up's no-op branch.
        }
        let width = bucket_width_ns(self.timeframe);
        let bucket = bar.ts_ns.div_euclid(width) * width;
        match self.cur {
            Some(cur) if cur.ts_ns.div_euclid(width) * width == bucket => {
                let cur = self.cur.as_mut().expect("checked Some above");
                cur.high = cur.high.max(bar.high);
                cur.low = cur.low.min(bar.low);
                cur.close = bar.close;
                cur.volume += bar.volume;
                None
            }
            Some(prev) => {
                self.cur = Some(bar);
                Some(prev)
            }
            None => {
                self.cur = Some(bar);
                None
            }
        }
    }

    pub fn flush(&mut self) -> Option<Bar> {
        self.cur.take()
    }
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

    /// THE equivalence property this module exists to prove: streaming
    /// `Roller` (push every bar, then flush) yields the identical bucket
    /// sequence as batch `roll_up` on the same bars — including the partial
    /// final bucket, and including the M1 pass-through case.
    fn assert_roller_matches_batch(bars: &[Bar], timeframe: Timeframe) {
        let batch = roll_up(bars, timeframe);
        let mut roller = Roller::new(timeframe);
        let mut streamed: Vec<Bar> = Vec::new();
        for &b in bars {
            if let Some(done) = roller.push(b) {
                streamed.push(done);
            }
        }
        if let Some(last) = roller.flush() {
            streamed.push(last);
        }
        assert_eq!(
            streamed, batch,
            "Roller disagreed with batch roll_up for {timeframe:?}"
        );
    }

    #[test]
    fn roller_matches_batch_roll_up_on_m1() {
        let bars = vec![bar(0, 1, 2, 0, 1, 10), bar(60_000_000_000, 1, 2, 0, 1, 10)];
        assert_roller_matches_batch(&bars, Timeframe::M1);
    }

    #[test]
    fn roller_matches_batch_roll_up_including_a_partial_final_bucket() {
        let min = 60_000_000_000i64;
        let bars = vec![
            bar(0, 10, 11, 9, 10, 100),
            bar(min, 10, 12, 10, 11, 100),
            bar(2 * min, 11, 13, 11, 12, 100),
            bar(3 * min, 12, 12, 10, 10, 100),
            bar(4 * min, 10, 15, 9, 14, 100),
            bar(5 * min, 14, 16, 13, 15, 100),
        ];
        assert_roller_matches_batch(&bars, Timeframe::M5);
    }

    #[test]
    fn roller_matches_batch_roll_up_on_empty_input() {
        assert_roller_matches_batch(&[], Timeframe::D1);
    }
}
