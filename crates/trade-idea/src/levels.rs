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

/// The bounds an analyst's levels are checked against (DECISIONS 24): the
/// idea gate's own floors, so the analyst is held to what a trade idea is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnalystLimits {
    /// Recomputed reward/risk at least this (the gate's 1.5).
    pub min_risk_reward: Decimal,
    /// The stop at least this many ATRs from the entry (the gate's 0.5
    /// noise floor).
    pub min_stop_atr: Decimal,
    /// And at most this many: a stop past it is not a bracket's.
    pub max_stop_atr: Decimal,
    /// |stated - recomputed| reward/risk above this is flagged.
    pub stated_tolerance: Decimal,
}

impl Default for AnalystLimits {
    fn default() -> Self {
        let gate = crate::IdeaGateConfig::default();
        Self {
            min_risk_reward: gate.min_risk_reward,
            min_stop_atr: gate.noise_stop_atr_fraction,
            max_stop_atr: Decimal::from(5),
            stated_tolerance: gate.stated_tolerance,
        }
    }
}

/// Check an analyst's proposed `stop` and `target` for `direction` from
/// `entry`, recomputing everything from the prices and the ask's own ATR.
/// Every problem is reported, never just the first. The analyst's stated
/// reward/risk is compared and flagged, never used.
pub fn check_analyst(
    direction: Direction,
    entry: Decimal,
    atr: Decimal,
    p: &contracts::levels_ask::AnalystProposal,
    limits: &AnalystLimits,
) -> contracts::levels_ask::AnalystCheck {
    let mut out = contracts::levels_ask::AnalystCheck::default();
    let (stop, target) = (p.stop, p.target);
    let long = matches!(direction, Direction::Long);
    let side = if long { "buy" } else { "sell" };
    for (what, px) in [("stop", stop), ("target", target)] {
        if px <= Decimal::ZERO {
            out.reasons
                .push(format!("the {what} is not a positive price"));
        } else if !crate::tick_ok(px) {
            out.reasons
                .push(format!("the {what} {px} is not on the price tick grid"));
        }
    }
    let stop_side_ok = if long { stop < entry } else { stop > entry };
    if !stop_side_ok {
        let want = if long { "below" } else { "above" };
        out.reasons.push(format!(
            "a {side}'s stop must be {want} the {entry} entry, not {stop}"
        ));
    }
    let target_side_ok = if long { target > entry } else { target < entry };
    if !target_side_ok {
        let want = if long { "above" } else { "below" };
        out.reasons.push(format!(
            "a {side}'s target must be {want} the {entry} entry, not {target}"
        ));
    }
    if let Some((risk, reward)) = crate::geometry(direction, entry, stop, target) {
        let rr = reward.checked_div(risk);
        out.risk_per_unit = Some(risk.normalize());
        out.reward_per_unit = Some(reward.normalize());
        out.risk_reward = rr.map(|r| r.round_dp_with_strategy(2, RoundingStrategy::ToZero));
        if let Some(r) = rr.filter(|r| *r < limits.min_risk_reward) {
            out.reasons.push(format!(
                "reward/risk {} is below {}",
                r.round_dp_with_strategy(2, RoundingStrategy::ToZero),
                limits.min_risk_reward.normalize()
            ));
        }
        if let (Some(r), Some(stated)) = (rr, p.stated_risk_reward) {
            out.stated_differs = (stated - r).abs() > limits.stated_tolerance;
        }
        if atr > Decimal::ZERO {
            if let Some(k) = risk.checked_div(atr) {
                out.stop_atr = Some(k.round_dp(2));
                if k < limits.min_stop_atr {
                    out.reasons.push(format!(
                        "the stop is {} ATR from the entry, inside the {} ATR noise floor",
                        k.round_dp(2),
                        limits.min_stop_atr.normalize()
                    ));
                } else if k > limits.max_stop_atr {
                    out.reasons.push(format!(
                        "the stop is {} ATR from the entry, past {} ATR",
                        k.round_dp(2),
                        limits.max_stop_atr.normalize()
                    ));
                }
            }
        }
    }
    out.ok = out.reasons.is_empty();
    out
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

    fn proposal(
        stop: &str,
        target: &str,
        stated: Option<&str>,
    ) -> contracts::levels_ask::AnalystProposal {
        contracts::levels_ask::AnalystProposal {
            stop: Decimal::from_str(stop).unwrap(),
            target: Decimal::from_str(target).unwrap(),
            stated_risk_reward: stated.map(|s| Decimal::from_str(s).unwrap()),
            rationale: "r".into(),
        }
    }

    /// A sound long is usable, and everything shown is recomputed.
    #[test]
    fn an_analyst_long_inside_the_bounds_is_usable() {
        let d = |s: &str| Decimal::from_str(s).unwrap();
        let c = check_analyst(
            Direction::Long,
            d("100"),
            d("2"),
            &proposal("97", "106", Some("2")),
            &AnalystLimits::default(),
        );
        assert!(c.ok, "{:?}", c.reasons);
        assert_eq!(c.risk_reward, Some(d("2")));
        assert_eq!(c.stop_atr, Some(d("1.5")));
        assert_eq!(
            (c.risk_per_unit, c.reward_per_unit),
            (Some(d("3")), Some(d("6")))
        );
        assert!(!c.stated_differs);
        // A short mirrors it.
        let s = check_analyst(
            Direction::Short,
            d("100"),
            d("2"),
            &proposal("103", "94", None),
            &AnalystLimits::default(),
        );
        assert!(s.ok, "{:?}", s.reasons);
    }

    /// Every way a proposal can be wrong is named, all at once.
    #[test]
    fn an_analyst_proposal_is_refused_for_each_broken_bound() {
        let d = |s: &str| Decimal::from_str(s).unwrap();
        let lim = AnalystLimits::default();
        let chk = |dir, stop: &str, target: &str| {
            check_analyst(dir, d("100"), d("2"), &proposal(stop, target, None), &lim)
        };
        // Wrong sides for a long.
        let c = chk(Direction::Long, "101", "99");
        assert!(!c.ok);
        assert!(c.reasons.iter().any(|r| r.contains("stop must be below")));
        assert!(c.reasons.iter().any(|r| r.contains("target must be above")));
        // Off the tick grid.
        let c = chk(Direction::Long, "97.005", "106");
        assert!(
            c.reasons.iter().any(|r| r.contains("tick grid")),
            "{:?}",
            c.reasons
        );
        // Inside the noise floor (0.4 ATR) and past the far bound (6 ATR).
        let c = chk(Direction::Long, "99.2", "110");
        assert!(
            c.reasons.iter().any(|r| r.contains("noise floor")),
            "{:?}",
            c.reasons
        );
        let c = chk(Direction::Long, "88", "130");
        assert!(
            c.reasons.iter().any(|r| r.contains("past 5 ATR")),
            "{:?}",
            c.reasons
        );
        // Reward/risk under 1.5.
        let c = chk(Direction::Long, "97", "104");
        assert_eq!(c.risk_reward, Some(d("1.33")));
        assert!(
            c.reasons.iter().any(|r| r.contains("below 1.5")),
            "{:?}",
            c.reasons
        );
        // A stated ratio the prices do not give is flagged, not trusted.
        let c = check_analyst(
            Direction::Long,
            d("100"),
            d("2"),
            &proposal("97", "106", Some("3")),
            &lim,
        );
        assert!(c.ok && c.stated_differs);
    }
}
