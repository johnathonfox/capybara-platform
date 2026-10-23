//! The swing funnel's sort key (`swing_v1`): a deterministic score, not a
//! forecast.
//!
//! Six terms, each clipped to [0, 1], and `rank_score` = their sum x 100 / 6,
//! so 0..=100 (plan item 11):
//! - reward to risk: `min(geometry_rr, 3) / 3`;
//! - level distance: `1 - distance% / IDEA_SWING_LEVEL_MAX_DIST_PCT`;
//! - trend strength: `min(|SMA20 - SMA50| / ATR, 3) / 3`; for a climax the
//!   flush depth instead, `(H20 - close) / ATR` long or `(close - L20) / ATR`
//!   short, over 6;
//! - volume: `min(ratio, 3) / 3` for breaks and climaxes, and
//!   `1 - min(ratio, 1.5) / 1.5` for pullbacks, which want quiet volume.
//!   Breaks and pullbacks read today's ratio; a climax reads its climactic
//!   bar's own (`evidence["climax_volume_ratio"]`, the bar the setup found
//!   among the last three), since the heavy bar may be a day or two back;
//! - relative strength: [`relative_strength_term`];
//! - liquidity: [`liquidity_tier`].
//!
//! It orders admitted setups; it predicts nothing. The scale numbers below
//! are `swing_v1` constants: a change to one is `swing_v2`.

use rust_decimal::Decimal;
use rust_decimal_macros::dec;

use contracts::idea::Direction;

use super::names::SetupFamily;
use super::setups::{Admitted, Structure, CLIMAX_VOLUME_RATIO};

/// How many terms the score averages.
pub const TERMS: Decimal = dec!(6);
/// Reward to risk at which its term is full.
pub const RR_FULL: Decimal = dec!(3);
/// `|SMA20 - SMA50|`, in ATRs, at which the trend term is full.
pub const TREND_FULL_ATR: Decimal = dec!(3);
/// A climax's flush depth, in ATRs, at which the trend term is full.
pub const CLIMAX_FLUSH_FULL_ATR: Decimal = dec!(6);
/// The volume ratio at which a break's or a climax's volume term is full.
pub const BREAK_VOLUME_FULL: Decimal = dec!(3);
/// The volume ratio at which a pullback's volume term is empty.
pub const PULLBACK_VOLUME_EMPTY: Decimal = dec!(1.5);
/// Relative strength is scaled over ±this many percentage points.
pub const RS_SPAN_POINTS: Decimal = dec!(10);
/// The relative-strength term without a benchmark (or the symbol's own
/// 20-session return): neutral.
pub const RS_NEUTRAL: Decimal = dec!(0.5);
/// Liquidity tiers by session dollar volume: below each bound, its term;
/// at or above the last bound, 1.
pub const LIQUIDITY_TIERS: [(Decimal, Decimal); 3] = [
    (dec!(100000000), dec!(0.25)),
    (dec!(500000000), dec!(0.5)),
    (dec!(2000000000), dec!(0.75)),
];

/// The liquidity term: a tier of the session's dollar volume (close x
/// volume): under $100M 0.25, under $500M 0.5, under $2B 0.75, else 1.
pub fn liquidity_tier(dollar_volume: Decimal) -> Decimal {
    LIQUIDITY_TIERS
        .iter()
        .find(|(below, _)| dollar_volume < *below)
        .map_or(Decimal::ONE, |(_, term)| *term)
}

/// The relative-strength term: the symbol's 20-session return minus the
/// benchmark's, in percentage points, negated for a short (weakness is a
/// short's strength), clamped to ±10 and mapped to [0, 1] as
/// `(x + 10) / 20`. 0.5 when either return is missing; the caller marks
/// `degraded::benchmark_unavailable` when it is the benchmark's.
pub fn relative_strength_term(
    direction: Direction,
    ret20: Option<Decimal>,
    benchmark_ret20: Option<Decimal>,
) -> Decimal {
    let (Some(own), Some(benchmark)) = (ret20, benchmark_ret20) else {
        return RS_NEUTRAL;
    };
    let edge = match direction {
        Direction::Long => own - benchmark,
        Direction::Short => benchmark - own,
    };
    let x = edge.clamp(-RS_SPAN_POINTS, RS_SPAN_POINTS);
    (x + RS_SPAN_POINTS) / (RS_SPAN_POINTS + RS_SPAN_POINTS)
}

/// The score of an admitted setup, 0..=100: the six terms, each clipped to
/// [0, 1], summed, x 100 / 6.
///
/// `s` is the symbol's [`Structure`] (the one the setup was detected on),
/// `rs_term` is [`relative_strength_term`]'s value (clipped again here),
/// `dollar_volume` the session's close x volume, and `level_max_dist_pct`
/// `IDEA_SWING_LEVEL_MAX_DIST_PCT`. A number the trend or volume term needs
/// that is missing makes that term 0 (for the volume term:
/// [`volume_ratio`]'s).
pub fn score(
    admitted: &Admitted,
    s: &Structure,
    rs_term: Decimal,
    dollar_volume: Decimal,
    level_max_dist_pct: Decimal,
) -> Decimal {
    let family = admitted.setup.name.family();
    let terms = [
        reward_risk_term(admitted.geometry_rr),
        level_distance_term(admitted.level_dist_pct, level_max_dist_pct),
        trend_term(admitted.setup.direction(), family, s),
        volume_term(family, volume_ratio(admitted, s)),
        clip(rs_term),
        liquidity_tier(dollar_volume),
    ];
    terms.iter().sum::<Decimal>() * Decimal::ONE_HUNDRED / TERMS
}

/// `x` clipped to [0, 1].
fn clip(x: Decimal) -> Decimal {
    x.clamp(Decimal::ZERO, Decimal::ONE)
}

/// `min(rr, 3) / 3`.
fn reward_risk_term(geometry_rr: Decimal) -> Decimal {
    clip(geometry_rr.min(RR_FULL) / RR_FULL)
}

/// `1 - distance / max`, 0 for a non-positive maximum.
fn level_distance_term(level_dist_pct: Decimal, max_pct: Decimal) -> Decimal {
    if max_pct <= Decimal::ZERO {
        return Decimal::ZERO;
    }
    level_dist_pct
        .checked_div(max_pct)
        .map_or(Decimal::ZERO, |r| clip(Decimal::ONE - r))
}

/// The trend term: the SMA spread in ATRs over 3, or a climax's flush
/// depth in ATRs over 6.
fn trend_term(direction: Direction, family: SetupFamily, s: &Structure) -> Decimal {
    let Some(atr) = s.atr14.filter(|a| *a > Decimal::ZERO) else {
        return Decimal::ZERO;
    };
    let (depth, full) = match family {
        SetupFamily::ClimaxReversal => {
            let depth = match direction {
                Direction::Long => s.h20.map(|(h20, _)| h20 - s.close),
                Direction::Short => s.l20.map(|(l20, _)| s.close - l20),
            };
            (depth, CLIMAX_FLUSH_FULL_ATR)
        }
        SetupFamily::TrendPullback | SetupFamily::BaseBreak => (
            s.sma20.zip(s.sma50).map(|(fast, slow)| (fast - slow).abs()),
            TREND_FULL_ATR,
        ),
    };
    depth
        .and_then(|d| d.checked_div(atr))
        .map_or(Decimal::ZERO, |in_atr| clip(in_atr.min(full) / full))
}

/// The ratio the volume term reads: for a climax, the climactic bar's own
/// (`evidence["climax_volume_ratio"]`, the bar the setup found among the
/// last three, today's or one or two sessions back); for a break or a
/// pullback, today's (`s.volume_ratio_20`).
fn volume_ratio(admitted: &Admitted, s: &Structure) -> Option<Decimal> {
    match admitted.setup.name.family() {
        SetupFamily::ClimaxReversal => admitted.setup.evidence.get(CLIMAX_VOLUME_RATIO).copied(),
        SetupFamily::BaseBreak | SetupFamily::TrendPullback => s.volume_ratio_20,
    }
}

/// The volume term: heavy volume for breaks and climaxes, quiet volume for
/// pullbacks.
fn volume_term(family: SetupFamily, ratio: Option<Decimal>) -> Decimal {
    let Some(ratio) = ratio else {
        return Decimal::ZERO;
    };
    match family {
        SetupFamily::BaseBreak | SetupFamily::ClimaxReversal => {
            clip(ratio.min(BREAK_VOLUME_FULL) / BREAK_VOLUME_FULL)
        }
        SetupFamily::TrendPullback => {
            clip(Decimal::ONE - ratio.min(PULLBACK_VOLUME_EMPTY) / PULLBACK_VOLUME_EMPTY)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::swing::names::SetupName;
    use crate::swing::setups::{self, fixtures, Limits, Setup};

    fn admitted(name: SetupName, geometry_rr: Decimal, level_dist_pct: Decimal) -> Admitted {
        Admitted {
            setup: Setup {
                name,
                level: dec!(100),
                level_kind: "sma20",
                entry_zone: (dec!(100), dec!(100)),
                invalidation: dec!(99),
                target_ref: dec!(102),
                evidence: BTreeMap::new(),
            },
            geometry_rr,
            level_dist_pct,
            stop_atr: dec!(1),
        }
    }

    /// [`admitted`] with the climactic bar's volume ratio in its evidence,
    /// as `climax_reversal` and `climax_top` record it.
    fn climax(
        name: SetupName,
        geometry_rr: Decimal,
        level_dist_pct: Decimal,
        climax_volume_ratio: Decimal,
    ) -> Admitted {
        let mut a = admitted(name, geometry_rr, level_dist_pct);
        a.setup
            .evidence
            .insert(CLIMAX_VOLUME_RATIO, climax_volume_ratio);
        a
    }

    /// Close 100, ATR 2, and the given averages, extremes and volume ratio.
    fn structure(
        sma20: Decimal,
        sma50: Decimal,
        h20: Decimal,
        l20: Decimal,
        volume_ratio: Decimal,
    ) -> Structure {
        Structure {
            close: dec!(100),
            atr14: Some(dec!(2)),
            sma20: Some(sma20),
            sma50: Some(sma50),
            h20: Some((h20, 3)),
            l20: Some((l20, 3)),
            volume_ratio_20: Some(volume_ratio),
            ..Structure::default()
        }
    }

    #[test]
    fn liquidity_tiers_at_their_bounds() {
        assert_eq!(liquidity_tier(dec!(-1)), dec!(0.25));
        assert_eq!(liquidity_tier(Decimal::ZERO), dec!(0.25));
        assert_eq!(liquidity_tier(dec!(99999999.99)), dec!(0.25));
        assert_eq!(liquidity_tier(dec!(100000000)), dec!(0.5));
        assert_eq!(liquidity_tier(dec!(499999999.99)), dec!(0.5));
        assert_eq!(liquidity_tier(dec!(500000000)), dec!(0.75));
        assert_eq!(liquidity_tier(dec!(1999999999.99)), dec!(0.75));
        assert_eq!(liquidity_tier(dec!(2000000000)), Decimal::ONE);
        assert_eq!(liquidity_tier(dec!(90000000000)), Decimal::ONE);
    }

    #[test]
    fn relative_strength_is_signed_for_the_side_and_clamped() {
        use Direction::{Long, Short};
        let rs = relative_strength_term;
        // Level with the benchmark: the middle.
        assert_eq!(rs(Long, Some(dec!(3)), Some(dec!(3))), dec!(0.5));
        assert_eq!(rs(Short, Some(dec!(3)), Some(dec!(3))), dec!(0.5));
        // 4 points ahead: (4 + 10) / 20 = 0.7 long; behind for a short,
        // (-4 + 10) / 20 = 0.3.
        assert_eq!(rs(Long, Some(dec!(6)), Some(dec!(2))), dec!(0.7));
        assert_eq!(rs(Short, Some(dec!(6)), Some(dec!(2))), dec!(0.3));
        // 5 points behind: (-5 + 10) / 20 = 0.25 long, 0.75 short.
        assert_eq!(rs(Long, Some(dec!(-4)), Some(dec!(1))), dec!(0.25));
        assert_eq!(rs(Short, Some(dec!(-4)), Some(dec!(1))), dec!(0.75));
        // At and past the clamps.
        assert_eq!(rs(Long, Some(dec!(12)), Some(dec!(2))), Decimal::ONE);
        assert_eq!(rs(Long, Some(dec!(40)), Some(dec!(2))), Decimal::ONE);
        assert_eq!(rs(Long, Some(dec!(-8)), Some(dec!(2))), Decimal::ZERO);
        assert_eq!(rs(Long, Some(dec!(-30)), Some(dec!(2))), Decimal::ZERO);
        assert_eq!(rs(Short, Some(dec!(-30)), Some(dec!(2))), Decimal::ONE);
        assert_eq!(rs(Short, Some(dec!(40)), Some(dec!(2))), Decimal::ZERO);
        // No benchmark, or no own return: neutral.
        assert_eq!(rs(Long, Some(dec!(6)), None), dec!(0.5));
        assert_eq!(rs(Short, Some(dec!(6)), None), dec!(0.5));
        assert_eq!(rs(Long, None, Some(dec!(2))), dec!(0.5));
        assert_eq!(rs(Long, None, None), dec!(0.5));
    }

    #[test]
    fn reward_risk_term_at_its_clips() {
        assert_eq!(reward_risk_term(Decimal::ZERO), Decimal::ZERO);
        assert_eq!(reward_risk_term(dec!(1.5)), dec!(0.5));
        assert_eq!(reward_risk_term(dec!(2.25)), dec!(0.75));
        assert_eq!(reward_risk_term(dec!(3)), Decimal::ONE);
        assert_eq!(reward_risk_term(dec!(7)), Decimal::ONE);
        assert_eq!(reward_risk_term(dec!(-1)), Decimal::ZERO);
    }

    #[test]
    fn level_distance_term_at_its_clips() {
        assert_eq!(level_distance_term(Decimal::ZERO, dec!(5)), Decimal::ONE);
        assert_eq!(level_distance_term(dec!(1), dec!(5)), dec!(0.8));
        assert_eq!(level_distance_term(dec!(2.5), dec!(5)), dec!(0.5));
        assert_eq!(level_distance_term(dec!(5), dec!(5)), Decimal::ZERO);
        assert_eq!(level_distance_term(dec!(6), dec!(5)), Decimal::ZERO);
        // Scaled by the configured maximum.
        assert_eq!(level_distance_term(dec!(1), dec!(2)), dec!(0.5));
        assert_eq!(level_distance_term(dec!(1), Decimal::ZERO), Decimal::ZERO);
    }

    #[test]
    fn trend_term_is_the_sma_spread_or_the_flush_depth() {
        use Direction::{Long, Short};
        use SetupFamily::{BaseBreak, ClimaxReversal, TrendPullback};
        // SMA spread 3 at ATR 2: 1.5 ATR, half of the full 3.
        let s = structure(dec!(101), dec!(98), dec!(110), dec!(90), dec!(1));
        assert_eq!(trend_term(Long, TrendPullback, &s), dec!(0.5));
        assert_eq!(trend_term(Long, BaseBreak, &s), dec!(0.5));
        // The spread's sign does not matter (a short's SMA20 is under).
        let s = structure(dec!(98), dec!(101), dec!(110), dec!(90), dec!(1));
        assert_eq!(trend_term(Short, TrendPullback, &s), dec!(0.5));
        // Exactly 3 ATR is full; more is clipped; none is 0.
        let s = structure(dec!(106), dec!(100), dec!(110), dec!(90), dec!(1));
        assert_eq!(trend_term(Long, TrendPullback, &s), Decimal::ONE);
        let s = structure(dec!(120), dec!(100), dec!(110), dec!(90), dec!(1));
        assert_eq!(trend_term(Long, TrendPullback, &s), Decimal::ONE);
        let s = structure(dec!(100), dec!(100), dec!(110), dec!(90), dec!(1));
        assert_eq!(trend_term(Long, TrendPullback, &s), Decimal::ZERO);
        // A climax long: H20 110 is 10 over the close, 5 ATR of a full 6.
        let s = structure(dec!(101), dec!(98), dec!(110), dec!(90), dec!(1));
        assert_eq!(trend_term(Long, ClimaxReversal, &s), dec!(5) / dec!(6));
        // A climax short: the close 9 over L20 91, 4.5 ATR: 0.75.
        let s = structure(dec!(101), dec!(98), dec!(110), dec!(91), dec!(1));
        assert_eq!(trend_term(Short, ClimaxReversal, &s), dec!(0.75));
        // 6 ATR and past it are full; a "flush" above the high is 0.
        let s = structure(dec!(101), dec!(98), dec!(112), dec!(90), dec!(1));
        assert_eq!(trend_term(Long, ClimaxReversal, &s), Decimal::ONE);
        let s = structure(dec!(101), dec!(98), dec!(130), dec!(90), dec!(1));
        assert_eq!(trend_term(Long, ClimaxReversal, &s), Decimal::ONE);
        let s = structure(dec!(101), dec!(98), dec!(99), dec!(90), dec!(1));
        assert_eq!(trend_term(Long, ClimaxReversal, &s), Decimal::ZERO);
        // Missing numbers make the term 0.
        let mut s = structure(dec!(101), dec!(98), dec!(110), dec!(90), dec!(1));
        s.atr14 = None;
        assert_eq!(trend_term(Long, TrendPullback, &s), Decimal::ZERO);
        let mut s = structure(dec!(101), dec!(98), dec!(110), dec!(90), dec!(1));
        s.atr14 = Some(Decimal::ZERO);
        assert_eq!(trend_term(Long, ClimaxReversal, &s), Decimal::ZERO);
        let mut s = structure(dec!(101), dec!(98), dec!(110), dec!(90), dec!(1));
        s.sma50 = None;
        assert_eq!(trend_term(Long, BaseBreak, &s), Decimal::ZERO);
        s.h20 = None;
        assert_eq!(trend_term(Long, ClimaxReversal, &s), Decimal::ZERO);
    }

    #[test]
    fn volume_term_rewards_heavy_breaks_and_quiet_pullbacks() {
        use SetupFamily::{BaseBreak, ClimaxReversal, TrendPullback};
        for heavy in [BaseBreak, ClimaxReversal] {
            assert_eq!(volume_term(heavy, Some(Decimal::ZERO)), Decimal::ZERO);
            assert_eq!(volume_term(heavy, Some(dec!(1.5))), dec!(0.5));
            assert_eq!(volume_term(heavy, Some(dec!(3))), Decimal::ONE);
            assert_eq!(volume_term(heavy, Some(dec!(4.5))), Decimal::ONE);
            assert_eq!(volume_term(heavy, None), Decimal::ZERO);
        }
        assert_eq!(
            volume_term(TrendPullback, Some(Decimal::ZERO)),
            Decimal::ONE
        );
        assert_eq!(volume_term(TrendPullback, Some(dec!(0.75))), dec!(0.5));
        assert_eq!(volume_term(TrendPullback, Some(dec!(1.5))), Decimal::ZERO);
        assert_eq!(volume_term(TrendPullback, Some(dec!(2))), Decimal::ZERO);
        assert_eq!(volume_term(TrendPullback, None), Decimal::ZERO);
    }

    #[test]
    fn a_climax_reads_its_climactic_bars_volume_and_the_rest_read_todays() {
        // Today quiet (0.6), the climactic bar heavy (2.4): a climax's term
        // is 2.4 / 3, whichever side.
        let s = structure(dec!(101), dec!(98), dec!(110), dec!(90), dec!(0.6));
        for name in [SetupName::ClimaxReversal, SetupName::ClimaxTop] {
            let a = climax(name, dec!(2), dec!(1), dec!(2.4));
            assert_eq!(volume_ratio(&a, &s), Some(dec!(2.4)), "{name:?}");
        }
        // Without the climactic bar's ratio the term has nothing to read: 0,
        // never today's in its place.
        let a = admitted(SetupName::ClimaxReversal, dec!(2), dec!(1));
        assert_eq!(volume_ratio(&a, &s), None);
        // Breaks and pullbacks read today's, even with that key present.
        for name in [
            SetupName::BaseBreak,
            SetupName::BaseBreakdown,
            SetupName::TrendPullback,
            SetupName::RallyToResistance,
        ] {
            let a = climax(name, dec!(2), dec!(1), dec!(2.4));
            assert_eq!(volume_ratio(&a, &s), Some(dec!(0.6)), "{name:?}");
        }

        // In the score: the same climax differs only by its climactic bar.
        // 2.4 / 3 = 0.8 against 1.2 / 3 = 0.4 is 0.4 of a term, 0.4 x 100 / 6.
        let heavy = climax(SetupName::ClimaxReversal, dec!(2), dec!(1), dec!(2.4));
        let light = climax(SetupName::ClimaxReversal, dec!(2), dec!(1), dec!(1.2));
        let gap = score(&heavy, &s, dec!(0.5), dec!(300000000), dec!(5))
            - score(&light, &s, dec!(0.5), dec!(300000000), dec!(5));
        assert_eq!(gap.round_dp(12), (dec!(40) / dec!(6)).round_dp(12));
        // Today's ratio does not move a climax's score.
        let busy = structure(dec!(101), dec!(98), dec!(110), dec!(90), dec!(3));
        assert_eq!(
            score(&heavy, &s, dec!(0.5), dec!(300000000), dec!(5)),
            score(&heavy, &busy, dec!(0.5), dec!(300000000), dec!(5))
        );
        let none = admitted(SetupName::ClimaxReversal, dec!(2), dec!(1));
        let gap = score(&heavy, &s, dec!(0.5), dec!(300000000), dec!(5))
            - score(&none, &s, dec!(0.5), dec!(300000000), dec!(5));
        assert_eq!(gap.round_dp(12), (dec!(80) / dec!(6)).round_dp(12));
    }

    #[test]
    fn a_break_scored_by_hand() {
        // reward to risk 2.25          -> 2.25 / 3          = 0.75
        // level 1% away of 5%          -> 1 - 1 / 5         = 0.8
        // SMAs 103 and 100, ATR 2      -> min(1.5, 3) / 3   = 0.5
        // volume ratio 1.8 (a break)   -> min(1.8, 3) / 3   = 0.6
        // 5 points ahead of SPY, long  -> (5 + 10) / 20     = 0.75
        // $300M traded                 -> tier              = 0.5
        // sum 3.9 x 100 / 6 = 65
        let a = admitted(SetupName::BaseBreak, dec!(2.25), dec!(1));
        let s = structure(dec!(103), dec!(100), dec!(110), dec!(90), dec!(1.8));
        let rs = relative_strength_term(Direction::Long, Some(dec!(7)), Some(dec!(2)));
        assert_eq!(rs, dec!(0.75));
        assert_eq!(score(&a, &s, rs, dec!(300000000), dec!(5)), dec!(65));
    }

    #[test]
    fn a_short_climax_scored_by_hand() {
        // reward to risk 4             -> min(4, 3) / 3     = 1
        // level 2.5% away of 5%        -> 1 - 2.5 / 5       = 0.5
        // close 100, L20 91, ATR 2     -> 4.5 / 6           = 0.75
        // climactic bar's ratio 1.65   -> 1.65 / 3          = 0.55
        //   (today's 0.4 is not read)
        // 10 points behind SPY, short  -> (10 + 10) / 20    = 1
        // $3B traded                   -> tier              = 1
        // sum 4.8 x 100 / 6 = 80
        let a = climax(SetupName::ClimaxTop, dec!(4), dec!(2.5), dec!(1.65));
        let s = structure(dec!(98), dec!(101), dec!(110), dec!(91), dec!(0.4));
        let rs = relative_strength_term(Direction::Short, Some(dec!(-8)), Some(dec!(2)));
        assert_eq!(score(&a, &s, rs, dec!(3000000000), dec!(5)), dec!(80));
    }

    #[test]
    fn a_pullback_scored_by_hand() {
        // reward to risk 1.5           -> 1.5 / 3           = 0.5
        // level 5% away of 5%          -> 1 - 5 / 5         = 0
        // SMAs 108 and 100, ATR 2      -> min(4, 3) / 3     = 1
        // volume ratio 0.6 (quiet)     -> 1 - 0.6 / 1.5     = 0.6
        // 2 points behind SPY, long    -> (-2 + 10) / 20    = 0.4
        // $200M traded                 -> tier              = 0.5
        // sum 3.0 x 100 / 6 = 50
        let a = admitted(SetupName::TrendPullback, dec!(1.5), dec!(5));
        let s = structure(dec!(108), dec!(100), dec!(110), dec!(90), dec!(0.6));
        let rs = relative_strength_term(Direction::Long, Some(dec!(1)), Some(dec!(3)));
        assert_eq!(score(&a, &s, rs, dec!(200000000), dec!(5)), dec!(50));
    }

    #[test]
    fn the_score_runs_from_the_lowest_tier_alone_to_100() {
        // Every term empty but liquidity, whose lowest tier is 0.25:
        // 0.25 x 100 / 6.
        let a = admitted(SetupName::TrendPullback, Decimal::ZERO, dec!(5));
        let s = structure(dec!(100), dec!(100), dec!(110), dec!(90), dec!(2));
        assert_eq!(
            score(&a, &s, Decimal::ZERO, Decimal::ZERO, dec!(5)),
            dec!(25) / dec!(6)
        );
        // Every term full.
        let a = admitted(SetupName::BaseBreak, dec!(3), Decimal::ZERO);
        let s = structure(dec!(106), dec!(100), dec!(110), dec!(90), dec!(3));
        assert_eq!(
            score(&a, &s, Decimal::ONE, dec!(2000000000), dec!(5)),
            dec!(100)
        );
        // A relative-strength term outside [0, 1] is clipped.
        assert_eq!(
            score(&a, &s, dec!(1.5), dec!(2000000000), dec!(5)),
            dec!(100)
        );
        let low = score(&a, &s, dec!(-0.5), dec!(2000000000), dec!(5));
        assert_eq!(low, score(&a, &s, Decimal::ZERO, dec!(2000000000), dec!(5)));
    }

    #[test]
    fn every_fixture_scores_between_0_and_100() {
        let limits = Limits {
            level_max_dist_pct: dec!(5),
            min_geometry_rr: dec!(1.5),
            min_stop_atr: dec!(0.5),
        };
        for bars in [
            fixtures::pullback(),
            fixtures::reflect(&fixtures::pullback()),
            fixtures::base(),
            fixtures::reflect(&fixtures::base()),
            fixtures::climax(),
            fixtures::reflect(&fixtures::climax()),
            fixtures::cofire(),
        ] {
            let s = setups::structure(&bars);
            let rs = |a: &Admitted| relative_strength_term(a.setup.direction(), s.ret20, None);
            let choice = setups::choose(&bars, &s, &SetupName::ALL, Some(true), &limits, |a| {
                score(a, &s, rs(a), dec!(250000000), limits.level_max_dist_pct)
            });
            let setups::Choice::Admitted { score: sc, .. } = choice else {
                panic!("{choice:?}");
            };
            assert!(sc > Decimal::ZERO && sc <= dec!(100), "{sc}");
        }
    }

    /// The climax fixture's heavy bar is one session back (ratio ≈ 2.33)
    /// and today's bar is ordinary (≈ 0.87): its volume term reads the
    /// former.
    #[test]
    fn the_climax_fixture_is_scored_on_its_climactic_bar() {
        let limits = Limits {
            level_max_dist_pct: dec!(5),
            min_geometry_rr: dec!(1.5),
            min_stop_atr: dec!(0.5),
        };
        for bars in [fixtures::climax(), fixtures::reflect(&fixtures::climax())] {
            let s = setups::structure(&bars);
            let choice = setups::choose(&bars, &s, &SetupName::ALL, Some(true), &limits, |_| {
                Decimal::ZERO
            });
            let setups::Choice::Admitted { best, .. } = choice else {
                panic!("{choice:?}");
            };
            let climactic = best.setup.evidence[CLIMAX_VOLUME_RATIO];
            let today = s.volume_ratio_20.unwrap();
            assert_eq!(climactic.round_dp(2), dec!(2.33));
            assert_eq!(today.round_dp(2), dec!(0.87));
            assert_eq!(volume_ratio(&best, &s), Some(climactic));
            assert_eq!(
                volume_term(SetupFamily::ClimaxReversal, volume_ratio(&best, &s)),
                climactic / dec!(3)
            );
        }
    }
}
