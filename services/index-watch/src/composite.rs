//! The index composite, pure (operator 2026-11-30: "all data about soxl
//! should come from the underlying constituent stocks"; "the weights should
//! equal the sox index"). Built from the constituents' own bars at the
//! index weights (SOXX's holdings, the stand-in for the index's, DECISIONS
//! 41), never from SOXL's price.
//!
//! Daily: chained from 100. Each session's close, high and low are the
//! weighted mean of the constituents' close, high and low against their own
//! previous close, over the names with both bars, the weights renormalized;
//! a session priced on under 80% of the weight is skipped. Live: the last
//! composite close times the weighted mean of the constituents' move from
//! their own last close.

use std::collections::BTreeMap;

use chrono::NaiveDate;
use context_sources::DailyBar;
use indicators::Ohlc;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

/// The composite's board symbol.
pub const SYMBOL: &str = "INDEX";
const MIN_COVERAGE: Decimal = dec!(0.8);

#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    pub session: NaiveDate,
    pub bar: Ohlc,
}

/// The composite's completed sessions, oldest first.
pub fn daily(
    done: &BTreeMap<&str, Vec<&DailyBar>>,
    weights: &BTreeMap<String, Decimal>,
) -> Vec<Session> {
    let total: Decimal = weights
        .values()
        .copied()
        .filter(|w| *w > Decimal::ZERO)
        .sum();
    if total.is_zero() {
        return Vec::new();
    }
    let by_day: BTreeMap<&str, BTreeMap<NaiveDate, &DailyBar>> = done
        .iter()
        .map(|(s, bars)| (*s, bars.iter().map(|b| (b.session, *b)).collect()))
        .collect();
    let mut sessions: Vec<NaiveDate> = by_day.values().flat_map(|m| m.keys().copied()).collect();
    sessions.sort();
    sessions.dedup();

    let mut out: Vec<Session> = Vec::new();
    let mut level = dec!(100);
    for pair in sessions.windows(2) {
        let (prev, day) = (pair[0], pair[1]);
        let (mut w_sum, mut c, mut h, mut l) =
            (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO, Decimal::ZERO);
        for (sym, w) in weights.iter().filter(|(_, w)| **w > Decimal::ZERO) {
            let Some(m) = by_day.get(sym.as_str()) else {
                continue;
            };
            let (Some(p), Some(b)) = (m.get(&prev), m.get(&day)) else {
                continue;
            };
            if p.close <= Decimal::ZERO {
                continue;
            }
            w_sum += *w;
            c += *w * (b.close / p.close - Decimal::ONE);
            h += *w * (b.high / p.close - Decimal::ONE);
            l += *w * (b.low / p.close - Decimal::ONE);
        }
        if w_sum < total * MIN_COVERAGE {
            continue;
        }
        let base = level;
        level = base * (Decimal::ONE + c / w_sum);
        out.push(Session {
            session: day,
            bar: Ohlc {
                high: (base * (Decimal::ONE + h / w_sum)).max(level),
                low: (base * (Decimal::ONE + l / w_sum)).min(level),
                close: level,
            },
        });
    }
    out
}

/// The weighted mean of the names' percent change from their own last
/// close, and the weight share it covers; `None` under 80% coverage.
pub fn live_change_pct(
    changes: &BTreeMap<String, Decimal>,
    weights: &BTreeMap<String, Decimal>,
) -> Option<Decimal> {
    let total: Decimal = weights
        .values()
        .copied()
        .filter(|w| *w > Decimal::ZERO)
        .sum();
    let (mut w_sum, mut acc) = (Decimal::ZERO, Decimal::ZERO);
    for (sym, chg) in changes {
        if let Some(w) = weights.get(sym).filter(|w| **w > Decimal::ZERO) {
            w_sum += *w;
            acc += *w * *chg;
        }
    }
    if total.is_zero() || w_sum < total * MIN_COVERAGE {
        return None;
    }
    Some((acc / w_sum).round_dp(4))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar(d: u32, close: Decimal, high: Decimal, low: Decimal) -> DailyBar {
        DailyBar {
            symbol: "X".into(),
            session: NaiveDate::from_ymd_opt(2026, 11, d).unwrap(),
            open: close,
            high,
            low,
            close,
            volume: dec!(1),
            vwap: None,
            trades: None,
        }
    }

    fn w(v: &[(&str, Decimal)]) -> BTreeMap<String, Decimal> {
        v.iter().map(|(k, x)| (k.to_string(), *x)).collect()
    }

    #[test]
    fn the_composite_chains_the_weighted_moves() {
        let a = [
            bar(2, dec!(100), dec!(100), dec!(100)),
            bar(3, dec!(110), dec!(112), dec!(100)),
            bar(4, dec!(99), dec!(110), dec!(99)),
        ];
        let b = [
            bar(2, dec!(50), dec!(50), dec!(50)),
            bar(3, dec!(45), dec!(50), dec!(44)),
            bar(4, dec!(45), dec!(46), dec!(44)),
        ];
        let done: BTreeMap<&str, Vec<&DailyBar>> =
            [("A", a.iter().collect()), ("B", b.iter().collect())]
                .into_iter()
                .collect();
        let weights = w(&[("A", dec!(75)), ("B", dec!(25))]);
        let s = daily(&done, &weights);
        assert_eq!(s.len(), 2);
        // Day 3: 0.75*10% - 0.25*10% = +5%.
        assert_eq!(s[0].bar.close, dec!(105.00));
        // High: 0.75*12% + 0 = +9%; low: 0 - 0.25*12% = -3%.
        assert_eq!(s[0].bar.high, dec!(109.00));
        assert_eq!(s[0].bar.low, dec!(97.00));
        // Day 4: A -10%, B 0: -7.5% of 105.
        assert_eq!(s[1].bar.close.round_dp(4), dec!(97.1250));
    }

    #[test]
    fn a_thin_session_is_skipped_and_the_live_move_needs_coverage() {
        let a = [
            bar(2, dec!(100), dec!(100), dec!(100)),
            bar(3, dec!(110), dec!(110), dec!(110)),
        ];
        let b = [bar(2, dec!(50), dec!(50), dec!(50))];
        let done: BTreeMap<&str, Vec<&DailyBar>> =
            [("A", a.iter().collect()), ("B", b.iter().collect())]
                .into_iter()
                .collect();
        // A alone is 60% of the weight on day 3: skipped.
        let weights = w(&[("A", dec!(60)), ("B", dec!(40))]);
        assert!(daily(&done, &weights).is_empty());
        let changes = w(&[("A", dec!(2)), ("B", dec!(-1))]);
        assert_eq!(live_change_pct(&changes, &weights), Some(dec!(0.8)));
        assert_eq!(live_change_pct(&w(&[("A", dec!(2))]), &weights), None);
    }
}
