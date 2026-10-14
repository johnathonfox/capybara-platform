//! Suggested bracket levels from volatility: the ticket's "Suggest levels".
//!
//! Deterministic and pure, like the gate beside it. A stop `k` average true
//! ranges from the operator's entry, and a target `r` times the resulting
//! risk past the entry, both rounded AWAY from the entry onto the equity tick
//! grid. Rounding away only widens the stop and lengthens the target, so the
//! stop is never closer than `k` ATRs and the recomputed reward/risk is never
//! below `r`. The risk and reward reported are [`crate::geometry`]'s, from
//! the rounded prices: nothing here is stated, everything is recomputed.
//!
//! [`atr`] is the one ATR in the repo: idea-scout's context facts (and so the
//! gate's noise-stop check) and the ticket's suggestion both read it.
use contracts::idea::Direction;
use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};

/// The three prices of one session that a true range needs.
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

/// Suggested levels, every number recomputed from the rounded prices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Suggestion {
    pub stop: Decimal,
    pub target: Decimal,
    /// Per share, from [`crate::geometry`].
    pub risk: Decimal,
    pub reward: Decimal,
    /// `reward / risk`, unrounded.
    pub risk_reward: Decimal,
}

/// Why no levels can be suggested.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoSuggestion {
    /// The entry is not positive, or not on the tick grid ([`crate::tick_ok`]).
    BadEntry,
    /// The ATR, `k` or `r` is not positive.
    BadInput,
    /// A long's stop would be at or below zero: the ATR is too wide for this
    /// entry.
    StopNotPositive,
    /// A short's target would be at or below zero.
    TargetNotPositive,
    /// The arithmetic left `Decimal`'s range.
    Overflow,
}

impl NoSuggestion {
    pub fn reason(self) -> &'static str {
        match self {
            NoSuggestion::BadEntry => "the entry is not a positive price on the tick grid",
            NoSuggestion::BadInput => "the ATR or a multiple is not positive",
            NoSuggestion::StopNotPositive => {
                "the stop would be at or below zero: the ATR is too wide for this entry"
            }
            NoSuggestion::TargetNotPositive => {
                "the target would be at or below zero: the ATR is too wide for this entry"
            }
            NoSuggestion::Overflow => "the numbers are out of range",
        }
    }
}

/// Decimal places of the tick for a price: 2 at or above $1, 4 below.
fn tick_dp(px: Decimal) -> u32 {
    if px >= Decimal::ONE {
        2
    } else {
        4
    }
}

/// `px` onto the tick grid, rounded down (`up == false`) or up.
fn to_tick(px: Decimal, up: bool) -> Decimal {
    let strategy = if up {
        RoundingStrategy::ToPositiveInfinity
    } else {
        RoundingStrategy::ToNegativeInfinity
    };
    px.round_dp_with_strategy(tick_dp(px), strategy)
}

/// The stop `k` ATRs from `entry` and the target `r` times the risk past it,
/// for `direction`. See the module doc for the rounding.
pub fn suggest(
    direction: Direction,
    entry: Decimal,
    atr: Decimal,
    k: Decimal,
    r: Decimal,
) -> Result<Suggestion, NoSuggestion> {
    if entry <= Decimal::ZERO || !crate::tick_ok(entry) {
        return Err(NoSuggestion::BadEntry);
    }
    if atr <= Decimal::ZERO || k <= Decimal::ZERO || r <= Decimal::ZERO {
        return Err(NoSuggestion::BadInput);
    }
    let distance = atr.checked_mul(k).ok_or(NoSuggestion::Overflow)?;
    let long = matches!(direction, Direction::Long);
    let stop = if long {
        entry.checked_sub(distance)
    } else {
        entry.checked_add(distance)
    }
    .ok_or(NoSuggestion::Overflow)?;
    if stop <= Decimal::ZERO {
        return Err(NoSuggestion::StopNotPositive);
    }
    // Away from the entry: down for a long's stop, up for a short's.
    let stop = to_tick(stop, !long);
    if stop <= Decimal::ZERO {
        return Err(NoSuggestion::StopNotPositive);
    }
    let risk = (entry - stop).abs();
    let reach = risk.checked_mul(r).ok_or(NoSuggestion::Overflow)?;
    let target = if long {
        entry.checked_add(reach)
    } else {
        entry.checked_sub(reach)
    }
    .ok_or(NoSuggestion::Overflow)?;
    if target <= Decimal::ZERO {
        return Err(NoSuggestion::TargetNotPositive);
    }
    let target = to_tick(target, long);
    if target <= Decimal::ZERO {
        return Err(NoSuggestion::TargetNotPositive);
    }
    let (risk, reward) =
        crate::geometry(direction, entry, stop, target).ok_or(NoSuggestion::Overflow)?;
    let risk_reward = reward.checked_div(risk).ok_or(NoSuggestion::Overflow)?;
    Ok(Suggestion {
        stop,
        target,
        risk,
        reward,
        risk_reward,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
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

    #[test]
    fn a_long_rounds_its_stop_down_and_its_target_up() {
        let s = suggest(Direction::Long, d("338.20"), d("4.123"), d("1"), d("2")).unwrap();
        // 338.20 - 4.123 = 334.077 -> 334.07; risk 4.13; 338.20 + 8.26.
        assert_eq!(s.stop, d("334.07"));
        assert_eq!(s.target, d("346.46"));
        assert_eq!(s.risk, d("4.13"));
        assert_eq!(s.reward, d("8.26"));
        assert_eq!(s.risk_reward, d("2"));
    }

    #[test]
    fn a_short_rounds_its_stop_up_and_its_target_down() {
        let s = suggest(Direction::Short, d("50.00"), d("1.234"), d("1.5"), d("2")).unwrap();
        // 50 + 1.851 = 51.851 -> 51.86; risk 1.86; 50 - 3.72.
        assert_eq!(s.stop, d("51.86"));
        assert_eq!(s.target, d("46.28"));
        assert!(s.risk_reward >= d("2"));
    }

    #[test]
    fn a_sub_dollar_price_keeps_four_places() {
        let s = suggest(Direction::Long, d("0.5123"), d("0.01234"), d("1"), d("2")).unwrap();
        assert_eq!(s.stop, d("0.4999"));
        assert_eq!(s.target, d("0.5371"));
        assert!(crate::tick_ok(s.stop) && crate::tick_ok(s.target));
    }

    #[test]
    fn what_cannot_be_suggested_says_why() {
        let long = Direction::Long;
        assert_eq!(
            suggest(long, d("338.205"), d("4"), d("1"), d("2")),
            Err(NoSuggestion::BadEntry)
        );
        assert_eq!(
            suggest(long, d("0"), d("4"), d("1"), d("2")),
            Err(NoSuggestion::BadEntry)
        );
        assert_eq!(
            suggest(long, d("10"), d("0"), d("1"), d("2")),
            Err(NoSuggestion::BadInput)
        );
        assert_eq!(
            suggest(long, d("3"), d("4"), d("1"), d("2")),
            Err(NoSuggestion::StopNotPositive)
        );
        assert_eq!(
            suggest(Direction::Short, d("3"), d("1"), d("1"), d("4")),
            Err(NoSuggestion::TargetNotPositive)
        );
    }

    fn tick_price() -> impl Strategy<Value = Decimal> {
        prop_oneof![
            (100i64..=500_000).prop_map(|c| Decimal::new(c, 2)),
            (1i64..=9_999).prop_map(|t| Decimal::new(t, 4)),
        ]
    }

    proptest! {
        #[test]
        fn a_suggestion_is_on_the_grid_ordered_and_never_tighter_than_asked(
            entry in tick_price(),
            atr_micro in 1i64..=200_000_000,
            k_twentieths in 10i64..=100,
            r_tenths in 15i64..=100,
            long in any::<bool>(),
        ) {
            let atr = Decimal::new(atr_micro, 6);
            let k = Decimal::new(k_twentieths * 5, 2);
            let r = Decimal::new(r_tenths, 1);
            let direction = if long { Direction::Long } else { Direction::Short };
            match suggest(direction, entry, atr, k, r) {
                Ok(s) => {
                    prop_assert!(crate::tick_ok(s.stop), "stop {}", s.stop);
                    prop_assert!(crate::tick_ok(s.target), "target {}", s.target);
                    prop_assert_eq!(
                        crate::geometry(direction, entry, s.stop, s.target),
                        Some((s.risk, s.reward))
                    );
                    prop_assert!(s.risk >= atr * k, "risk {} < {}", s.risk, atr * k);
                    prop_assert!(s.reward >= s.risk * r, "rr {} < {}", s.risk_reward, r);
                    prop_assert!(s.risk_reward >= r);
                }
                Err(NoSuggestion::StopNotPositive) => prop_assert!(long && atr * k >= entry - Decimal::new(1, 4)),
                Err(NoSuggestion::TargetNotPositive) => prop_assert!(!long),
                Err(e) => prop_assert!(false, "unexpected {:?}", e),
            }
        }
    }
}
