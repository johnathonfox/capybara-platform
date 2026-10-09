//! Structural filters, ported from v1 `structural_filters.py`. Each returns
//! `Ok(())` to keep a candidate or `Err(reason)` with the reason string that
//! goes into the scan's drop counts. Where v1 failed open (a missing quote, a
//! news vendor error), so does this: these are funnel filters, and the
//! deterministic idea gate and the operator come later.

use chrono::{Datelike, NaiveDate, Weekday};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

use context_sources::{DailyBar, QuoteFacts};
use contracts::idea_ops::drop_reason;

pub type Verdict = Result<(), &'static str>;

pub fn price_floor(price: Decimal, min_price: Decimal) -> Verdict {
    if price < min_price {
        Err(drop_reason::PRICE_BELOW_FLOOR)
    } else {
        Ok(())
    }
}

/// Bid-ask spread in basis points of the mid. `None` without a usable quote.
pub fn spread_bps(q: Option<&QuoteFacts>) -> Option<Decimal> {
    let q = q?;
    if q.bid <= Decimal::ZERO || q.ask <= Decimal::ZERO {
        return None;
    }
    let mid = (q.ask + q.bid) / dec!(2);
    Some((q.ask - q.bid) / mid * dec!(10000))
}

/// v1 `check_spread`: fails open when the quote is missing or one-sided.
pub fn spread(q: Option<&QuoteFacts>, max_bps: Decimal) -> Verdict {
    match spread_bps(q) {
        Some(bps) if bps > max_bps => Err(drop_reason::SPREAD_TOO_WIDE),
        _ => Ok(()),
    }
}

/// v1 `check_volume_floor`: mean volume of the last 20 bars (or as many as
/// exist, at least 5). Fails closed under 5 bars.
pub fn volume_floor(bars: &[DailyBar], min_avg: Decimal) -> Verdict {
    if bars.len() < 5 {
        return Err(drop_reason::INSUFFICIENT_HISTORY);
    }
    let w = &bars[bars.len().saturating_sub(20)..];
    let avg = w.iter().map(|b| b.volume).sum::<Decimal>() / Decimal::from(w.len());
    if avg < min_avg {
        Err(drop_reason::AVG_VOLUME_BELOW_FLOOR)
    } else {
        Ok(())
    }
}

/// v1 `trading_days_until`: weekdays from `today` to `target`, 0 on the same
/// day, negative in the past. Holidays are ignored, as in v1: the default
/// two-day blackout is conservative enough to absorb that error.
pub fn trading_days_until(target: NaiveDate, today: NaiveDate) -> i64 {
    if target == today {
        return 0;
    }
    let step = if target > today { 1 } else { -1 };
    let mut cursor = today;
    let mut count = 0;
    while cursor != target {
        cursor = if step > 0 {
            cursor.succ_opt().expect("date in range")
        } else {
            cursor.pred_opt().expect("date in range")
        };
        if !matches!(cursor.weekday(), Weekday::Sat | Weekday::Sun) {
            count += step;
        }
    }
    count
}

/// v1 `check_earnings_blackout`. `next` is the symbol's next earnings date,
/// `None` when the calendar shows none in its window (fails open, as v1).
pub fn earnings_blackout(next: Option<NaiveDate>, today: NaiveDate, blackout_days: i64) -> Verdict {
    match next.map(|d| trading_days_until(d, today)) {
        Some(days) if (0..=blackout_days).contains(&days) => Err(drop_reason::EARNINGS_BLACKOUT),
        _ => Ok(()),
    }
}

/// v1 `check_news_availability`: at least `min` articles in the window. A
/// vendor error (`None`) fails open, as v1.
pub fn news_available(count: Option<usize>, min: usize) -> Verdict {
    match count {
        Some(n) if n < min => Err(drop_reason::NO_RECENT_NEWS),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    fn q(bid: Decimal, ask: Decimal) -> QuoteFacts {
        QuoteFacts {
            bid,
            ask,
            bid_size: dec!(1),
            ask_size: dec!(1),
            at: Utc::now(),
        }
    }

    #[test]
    fn spread_matches_v1_math_and_fails_open() {
        // (100.10 - 99.90) / 100.00 * 10000 = 20 bps
        assert_eq!(
            spread_bps(Some(&q(dec!(99.90), dec!(100.10)))),
            Some(dec!(20))
        );
        assert_eq!(
            spread(Some(&q(dec!(99.90), dec!(100.10))), dec!(50)),
            Ok(())
        );
        assert_eq!(
            spread(Some(&q(dec!(99), dec!(101))), dec!(50)),
            Err("spread_too_wide")
        );
        assert_eq!(spread(None, dec!(50)), Ok(()));
        assert_eq!(spread(Some(&q(dec!(0), dec!(101))), dec!(50)), Ok(()));
    }

    #[test]
    fn trading_days_skip_weekends() {
        // Thu 2026-10-01 → Fri 1, Mon 2 (Sat/Sun skipped), Tue 3.
        assert_eq!(trading_days_until(d(2026, 10, 1), d(2026, 10, 1)), 0);
        assert_eq!(trading_days_until(d(2026, 10, 2), d(2026, 10, 1)), 1);
        assert_eq!(trading_days_until(d(2026, 10, 5), d(2026, 10, 1)), 2);
        assert_eq!(trading_days_until(d(2026, 10, 6), d(2026, 10, 1)), 3);
        assert_eq!(trading_days_until(d(2026, 9, 28), d(2026, 10, 1)), -3);
    }

    #[test]
    fn earnings_blackout_window() {
        let today = d(2026, 10, 1);
        assert_eq!(
            earnings_blackout(Some(d(2026, 10, 1)), today, 2),
            Err("earnings_blackout")
        );
        assert_eq!(
            earnings_blackout(Some(d(2026, 10, 5)), today, 2),
            Err("earnings_blackout")
        );
        assert_eq!(earnings_blackout(Some(d(2026, 10, 6)), today, 2), Ok(()));
        assert_eq!(earnings_blackout(Some(d(2026, 9, 30)), today, 2), Ok(()));
        assert_eq!(earnings_blackout(None, today, 2), Ok(()));
    }

    #[test]
    fn news_and_price() {
        assert_eq!(news_available(Some(0), 1), Err("no_recent_news"));
        assert_eq!(news_available(Some(1), 1), Ok(()));
        assert_eq!(news_available(None, 1), Ok(()));
        assert_eq!(
            price_floor(dec!(0.99), dec!(1)),
            Err(drop_reason::PRICE_BELOW_FLOOR)
        );
        assert_eq!(price_floor(dec!(1), dec!(1)), Ok(()));
    }
}
