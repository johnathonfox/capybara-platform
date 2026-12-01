//! Pure indicator arithmetic (DECISIONS 30).
//!
//! One implementation of each indicator, shared by every caller: the order
//! ticket's suggested levels and idea-scout (through `trade_idea::levels`),
//! and later spec-engine and the SOXL desk. Everything here is `rust_decimal`
//! (principle 4), takes plain values in and returns values out, and touches
//! no network, vendor client or clock, so backtest and live compute the same
//! numbers (principle 8).
//!
//! Open-source TA crates compute in `f64` and are not used here; they may be
//! added later as test-only references.

use rust_decimal::Decimal;

/// One bar's high, low and close: what a true range needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ohlc {
    pub high: Decimal,
    pub low: Decimal,
    pub close: Decimal,
}

/// Average true range over `period` sessions, Wilder smoothing, in price
/// units. `bars` are oldest first; every bar after the first contributes one
/// true range, so at least `period + 1` bars are needed (`None` below that,
/// or for a zero period). The result depends on how many bars are given:
/// Wilder's smoothing runs over all of them after the first `period`.
pub fn atr(bars: &[Ohlc], period: usize) -> Option<Decimal> {
    if period == 0 || bars.len() < period + 1 {
        return None;
    }
    let tr: Vec<Decimal> = bars
        .windows(2)
        .map(|w| {
            let (h, l, pc) = (w[1].high, w[1].low, w[0].close);
            (h - l).max((h - pc).abs()).max((l - pc).abs())
        })
        .collect();
    let p = Decimal::from(period);
    let mut atr = tr[..period].iter().copied().sum::<Decimal>() / p;
    for t in &tr[period..] {
        atr = (atr * (p - Decimal::ONE) + *t) / p;
    }
    Some(atr)
}

/// Running volume-weighted average price: for each bar, the VWAP from the
/// first bar through that one, priced at the bar's typical price
/// (high + low + close) / 3 weighted by its volume. `bars` and `volumes`
/// are oldest first and paired by index (extra entries on either side are
/// ignored). A bar reads `None` while no volume has traded yet.
///
/// The caller chooses the anchor by the bars it passes (the watch's chart
/// passes one regular session). From 1-minute bars this is the usual
/// charting approximation, not a trade-by-trade VWAP.
pub fn running_vwap(bars: &[Ohlc], volumes: &[Decimal]) -> Vec<Option<Decimal>> {
    let three = Decimal::from(3);
    let mut pv = Decimal::ZERO;
    let mut vol = Decimal::ZERO;
    bars.iter()
        .zip(volumes)
        .map(|(b, v)| {
            pv += (b.high + b.low + b.close) / three * *v;
            vol += *v;
            (!vol.is_zero()).then(|| pv / vol)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    #[test]
    fn vwap_weights_each_typical_price_by_its_volume() {
        // Typical prices 10 and 13 (12+14+13 = 39, / 3).
        let bars = [bar("11", "9", "10"), bar("14", "12", "13")];
        let v = running_vwap(&bars, &[d("100"), d("300")]);
        assert_eq!(v[0], Some(d("10")));
        // (10 x 100 + 13 x 300) / 400 = 4900 / 400.
        assert_eq!(v[1], Some(d("12.25")));
    }

    #[test]
    fn vwap_is_none_until_volume_trades() {
        let bars = [bar("11", "9", "10"), bar("14", "12", "13")];
        let v = running_vwap(&bars, &[d("0"), d("50")]);
        assert_eq!(v[0], None);
        assert_eq!(v[1], Some(d("13")));
        assert!(running_vwap(&[], &[]).is_empty());
    }

    fn bar(h: &str, l: &str, c: &str) -> Ohlc {
        Ohlc {
            high: d(h),
            low: d(l),
            close: d(c),
        }
    }

    #[test]
    fn atr_needs_one_more_bar_than_its_period() {
        let flat = vec![bar("10", "10", "10"); 14];
        assert_eq!(atr(&flat, 14), None);
        let flat = vec![bar("10", "10", "10"); 15];
        assert_eq!(atr(&flat, 14), Some(Decimal::ZERO));
        assert_eq!(atr(&flat, 0), None);
    }

    #[test]
    fn atr_takes_the_widest_of_the_three_ranges_and_smooths_wilder_style() {
        // Period 2. True ranges: 2 (h-l), 3 (gap up: h - prev close),
        // 4 (gap down: prev close - l).
        let bars = [
            bar("11", "9", "10"),
            bar("11", "9", "10"),
            bar("13", "12", "12.5"),
            bar("10", "8.5", "9"),
        ];
        // Seed: mean(2, 3) = 2.5; then (2.5 * 1 + 4) / 2 = 3.25.
        assert_eq!(atr(&bars, 2), Some(d("3.25")));
    }
}
