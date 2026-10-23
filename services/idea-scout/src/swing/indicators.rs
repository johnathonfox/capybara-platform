//! Pure indicators over oldest-first daily bars, for the swing funnel.
//!
//! The ones `swing_v1` needs that `screener.rs` does not already have. The
//! swing funnel reuses `screener::{atr_14, atr_14_pct, rsi_14,
//! bollinger_position, volume_ratio_20}` as they are (the ATR is the gate's
//! own), so only simple moving averages, window extremes and returns live
//! here.
//!
//! Every function looks back from the LAST bar, returns `None` when there
//! are too few bars (or a zero window), and uses checked arithmetic, so none
//! of them panics on any input.

use rust_decimal::Decimal;

use context_sources::DailyBar;

/// The mean close of the last `n` bars, the last bar included. `None` for
/// `n == 0` or fewer than `n` bars.
pub fn sma(bars: &[DailyBar], n: usize) -> Option<Decimal> {
    if n == 0 || bars.len() < n {
        return None;
    }
    let sum = bars[bars.len() - n..]
        .iter()
        .try_fold(Decimal::ZERO, |acc, b| acc.checked_add(b.close))?;
    sum.checked_div(Decimal::from(n))
}

/// The simple moving average over `n` bars as it stood `back` bars before
/// the last: [`sma`] of `bars` without their last `back` bars. `back == 0`
/// is [`sma`] itself. `None` without `n + back` bars.
pub fn sma_back(bars: &[DailyBar], n: usize, back: usize) -> Option<Decimal> {
    let end = bars.len().checked_sub(back)?;
    sma(&bars[..end], n)
}

/// The highest high of the last `n` bars and how many bars ago it was set
/// (0 = the last bar). On a tie the most recent bar wins, so a level that
/// was retested is dated by its latest touch. `None` for `n == 0` or fewer
/// than `n` bars.
pub fn highest_high(bars: &[DailyBar], n: usize) -> Option<(Decimal, usize)> {
    extreme(bars, n, |b| b.high, |candidate, best| candidate > best)
}

/// The lowest low of the last `n` bars and how many bars ago it was set
/// (0 = the last bar). On a tie the most recent bar wins. `None` for
/// `n == 0` or fewer than `n` bars.
pub fn lowest_low(bars: &[DailyBar], n: usize) -> Option<(Decimal, usize)> {
    extreme(bars, n, |b| b.low, |candidate, best| candidate < best)
}

/// Walks the window newest first, so a strictly better value is needed to
/// replace the current extreme: ties keep the most recent bar.
fn extreme(
    bars: &[DailyBar],
    n: usize,
    value: impl Fn(&DailyBar) -> Decimal,
    better: impl Fn(Decimal, Decimal) -> bool,
) -> Option<(Decimal, usize)> {
    if n == 0 || bars.len() < n {
        return None;
    }
    let mut best: Option<(Decimal, usize)> = None;
    for (ago, bar) in bars.iter().rev().take(n).enumerate() {
        let v = value(bar);
        match best {
            Some((b, _)) if !better(v, b) => {}
            _ => best = Some((v, ago)),
        }
    }
    best
}

/// The percent return over `n` sessions: `(close_last / close_{last-n} - 1)
/// x 100`. `None` for `n == 0`, without `n + 1` bars, or when the base close
/// is not positive.
pub fn ret_pct(bars: &[DailyBar], n: usize) -> Option<Decimal> {
    if n == 0 || bars.len() < n + 1 {
        return None;
    }
    let last = bars[bars.len() - 1].close;
    let base = bars[bars.len() - 1 - n].close;
    if base <= Decimal::ZERO {
        return None;
    }
    last.checked_div(base)?
        .checked_sub(Decimal::ONE)?
        .checked_mul(Decimal::ONE_HUNDRED)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;
    use rust_decimal_macros::dec;

    /// A bar whose session is `i` days after 2026-01-01; open = close.
    fn bar(i: usize, high: Decimal, low: Decimal, close: Decimal) -> DailyBar {
        DailyBar {
            symbol: "T".into(),
            session: NaiveDate::from_ymd_opt(2026, 1, 1).unwrap() + chrono::Days::new(i as u64),
            open: close,
            high,
            low,
            close,
            volume: dec!(1000),
            vwap: None,
            trades: None,
        }
    }

    /// Closes as given, each bar's high = close + 1 and low = close - 1.
    fn closes(cs: &[Decimal]) -> Vec<DailyBar> {
        cs.iter()
            .enumerate()
            .map(|(i, c)| bar(i, *c + Decimal::ONE, *c - Decimal::ONE, *c))
            .collect()
    }

    /// Closes 1, 2, ..., n.
    fn ramp(n: usize) -> Vec<DailyBar> {
        let cs: Vec<Decimal> = (1..=n).map(Decimal::from).collect();
        closes(&cs)
    }

    #[test]
    fn sma_is_the_mean_close_of_the_last_n() {
        let bars = ramp(10); // closes 1..=10
                             // (8 + 9 + 10) / 3 = 27 / 3 = 9
        assert_eq!(sma(&bars, 3), Some(dec!(9)));
        // (7 + 8 + 9 + 10) / 4 = 34 / 4 = 8.5
        assert_eq!(sma(&bars, 4), Some(dec!(8.5)));
        // all ten: 55 / 10 = 5.5
        assert_eq!(sma(&bars, 10), Some(dec!(5.5)));
        // the last bar alone
        assert_eq!(sma(&bars, 1), Some(dec!(10)));
        // a non-terminating mean keeps Decimal's precision:
        // closes 2, 2, 3 -> 7 / 3 = 2.333...
        let thirds = closes(&[dec!(2), dec!(2), dec!(3)]);
        assert_eq!(sma(&thirds, 3), Some(dec!(7).checked_div(dec!(3)).unwrap()));
    }

    #[test]
    fn sma_needs_n_bars_and_a_window() {
        let bars = ramp(10);
        assert_eq!(sma(&bars, 11), None);
        assert_eq!(sma(&bars, 0), None);
        assert_eq!(sma(&[], 1), None);
        assert_eq!(sma(&[], 0), None);
    }

    #[test]
    fn sma_back_is_the_average_back_bars_ago() {
        let bars = ramp(10);
        // SMA3 one bar back: closes 7, 8, 9 -> 24 / 3 = 8
        assert_eq!(sma_back(&bars, 3, 1), Some(dec!(8)));
        // SMA3 seven bars back: closes 1, 2, 3 -> 6 / 3 = 2
        assert_eq!(sma_back(&bars, 3, 7), Some(dec!(2)));
        // SMA5 five bars back: closes 1..=5 -> 15 / 5 = 3
        assert_eq!(sma_back(&bars, 5, 5), Some(dec!(3)));
        // back 0 is the plain SMA
        assert_eq!(sma_back(&bars, 3, 0), sma(&bars, 3));
        // 3 + 8 = 11 bars needed, 10 given
        assert_eq!(sma_back(&bars, 3, 8), None);
        // more bars back than there are
        assert_eq!(sma_back(&bars, 1, 11), None);
        assert_eq!(sma_back(&bars, 0, 1), None);
    }

    #[test]
    fn sma50_ten_bars_back_on_sixty_bars() {
        // The setups' slope: SMA50 now against SMA50 ten bars earlier, on
        // closes 1..=60. Now: closes 11..=60, mean (11 + 60) / 2 = 35.5.
        // Ten back: closes 1..=50, mean (1 + 50) / 2 = 25.5. Slope 10.
        let bars = ramp(60);
        assert_eq!(sma(&bars, 50), Some(dec!(35.5)));
        assert_eq!(sma_back(&bars, 50, 10), Some(dec!(25.5)));
        assert_eq!(sma_back(&bars[..59], 50, 10), None);
    }

    #[test]
    fn highest_high_and_lowest_low_carry_their_age() {
        // highs = close + 1, lows = close - 1
        let bars = closes(&[dec!(5), dec!(9), dec!(7), dec!(3), dec!(6)]);
        // last 5 highs 6, 10, 8, 4, 7: max 10, set 3 bars before the last
        assert_eq!(highest_high(&bars, 5), Some((dec!(10), 3)));
        // last 3 highs 8, 4, 7: max 8, 2 bars ago
        assert_eq!(highest_high(&bars, 3), Some((dec!(8), 2)));
        // last bar alone
        assert_eq!(highest_high(&bars, 1), Some((dec!(7), 0)));
        // last 5 lows 4, 8, 6, 2, 5: min 2, 1 bar ago
        assert_eq!(lowest_low(&bars, 5), Some((dec!(2), 1)));
        // last 2 lows 2, 5: min 2, 1 bar ago
        assert_eq!(lowest_low(&bars, 2), Some((dec!(2), 1)));
        assert_eq!(lowest_low(&bars, 1), Some((dec!(5), 0)));
    }

    #[test]
    fn a_tied_extreme_is_dated_by_its_most_recent_touch() {
        // highs 11, 10, 11, 9: two bars at 11, three and one bars ago
        let bars = closes(&[dec!(10), dec!(9), dec!(10), dec!(8)]);
        assert_eq!(highest_high(&bars, 4), Some((dec!(11), 1)));
        // lows 7, 8, 7, 9: two bars at 7, three and one bars ago
        let lows = closes(&[dec!(8), dec!(9), dec!(8), dec!(10)]);
        assert_eq!(lowest_low(&lows, 4), Some((dec!(7), 1)));
        // a flat window: every bar ties, the last bar wins
        let flat = closes(&[dec!(4), dec!(4), dec!(4)]);
        assert_eq!(highest_high(&flat, 3), Some((dec!(5), 0)));
        assert_eq!(lowest_low(&flat, 3), Some((dec!(3), 0)));
    }

    #[test]
    fn extremes_need_n_bars_and_a_window() {
        let bars = ramp(4);
        assert_eq!(highest_high(&bars, 5), None);
        assert_eq!(lowest_low(&bars, 5), None);
        assert_eq!(highest_high(&bars, 0), None);
        assert_eq!(lowest_low(&bars, 0), None);
        assert_eq!(highest_high(&[], 1), None);
        assert_eq!(lowest_low(&[], 1), None);
    }

    #[test]
    fn extremes_read_highs_and_lows_not_closes() {
        // closes 1..=5, highs 2..=6, lows 0..=4; then a long upper wick on
        // the third bar (high 20 on a close of 3) and a long lower wick on
        // the fourth (low -1 on a close of 4).
        let mut bars = ramp(5);
        bars[2].high = dec!(20);
        bars[3].low = dec!(-1);
        assert_eq!(highest_high(&bars, 5), Some((dec!(20), 2)));
        assert_eq!(lowest_low(&bars, 5), Some((dec!(-1), 1)));
    }

    #[test]
    fn ret_pct_is_the_percent_change_over_n_sessions() {
        // closes 80, 90, 100: over 2 sessions (100 / 80 - 1) x 100 = 25
        let bars = closes(&[dec!(80), dec!(90), dec!(100)]);
        assert_eq!(ret_pct(&bars, 2), Some(dec!(25)));
        // over 1 session (100 / 90 - 1) x 100 = 11.111...
        let one = ret_pct(&bars, 1).unwrap();
        assert_eq!(one.round_dp(6), dec!(11.111111));
        // a fall: closes 50, 40 -> (40 / 50 - 1) x 100 = -20
        let down = closes(&[dec!(50), dec!(40)]);
        assert_eq!(ret_pct(&down, 1), Some(dec!(-20)));
        // unchanged -> 0
        let flat = closes(&[dec!(7), dec!(7)]);
        assert_eq!(ret_pct(&flat, 1), Some(dec!(0)));
    }

    #[test]
    fn ret_pct_needs_a_positive_base_and_n_plus_one_bars() {
        let bars = closes(&[dec!(80), dec!(90), dec!(100)]);
        assert_eq!(ret_pct(&bars, 3), None);
        assert_eq!(ret_pct(&bars, 0), None);
        assert_eq!(ret_pct(&[], 1), None);
        let zero_base = closes(&[dec!(0), dec!(10)]);
        assert_eq!(ret_pct(&zero_base, 1), None);
        let negative_base = closes(&[dec!(-5), dec!(10)]);
        assert_eq!(ret_pct(&negative_base, 1), None);
    }

    #[test]
    fn ret20_and_ret60_on_a_ramp() {
        // closes 1..=61: ret60 = (61 / 1 - 1) x 100 = 6000;
        // ret20 = (61 / 41 - 1) x 100 = 20 / 41 x 100 = 48.780487...
        let bars = ramp(61);
        assert_eq!(ret_pct(&bars, 60), Some(dec!(6000)));
        assert_eq!(ret_pct(&bars, 20).unwrap().round_dp(6), dec!(48.780488));
        assert_eq!(ret_pct(&bars[..60], 60), None);
    }
}
