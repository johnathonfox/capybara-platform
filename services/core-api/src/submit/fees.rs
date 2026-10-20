//! Alpaca's published fee schedule, as an ASSUMPTION we can check the broker
//! against. Full context and sources: `docs/reference/alpaca-fee-schedule.md`.
//!
//! # This must never correct the ledger
//!
//! `position_adjustments` is populated only from Alpaca's own activities: the
//! `CFEE` in-kind fee and the `SPLIT` legs of a stock split (F-43), each named
//! by the broker with a signed quantity and a stable id. That is
//! why B5-BL9 needed no tolerance threshold, and why nothing can hide under one.
//! Computing a fee from this table and subtracting it would reintroduce exactly
//! the invented number that design removed.
//!
//! These rates are for **expectation and alerting only**. "The fee we were
//! charged is not the fee we expected" is a question worth raising; it is never
//! a correction to apply.
//!
//! Nothing calls this yet — the reconciliation is `B5-BL9b`. It is written down
//! now so the assumption is falsifiable rather than implicit.

use rust_decimal::Decimal;

/// One row of the volume-tiered crypto schedule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeeTier {
    /// Inclusive lower bound of trailing 30-day crypto volume, in USD.
    pub min_volume_usd: u64,
    /// Exclusive upper bound; `None` on the top tier.
    pub max_volume_usd: Option<u64>,
    /// Maker rate as a fraction (`0.0015` == 0.15%).
    pub maker: Decimal,
    /// Taker rate as a fraction (`0.0025` == 0.25%).
    pub taker: Decimal,
}

/// Alpaca's crypto maker/taker schedule, tier 1 first.
///
/// Tiers recalculate daily at 3am EST from trailing 30-day CRYPTO volume;
/// equities volume does not count. Read from documentation 2026-08-06 — only
/// tier 1 has ever been exercised by this account.
pub fn crypto_tiers() -> [FeeTier; 8] {
    // `Decimal::new(m, 4)` is m * 10^-4, so 25 => 0.0025 == 0.25%.
    let d = |m: i64| Decimal::new(m, 4);
    [
        FeeTier {
            min_volume_usd: 0,
            max_volume_usd: Some(100_000),
            maker: d(15),
            taker: d(25),
        },
        FeeTier {
            min_volume_usd: 100_000,
            max_volume_usd: Some(500_000),
            maker: d(12),
            taker: d(22),
        },
        FeeTier {
            min_volume_usd: 500_000,
            max_volume_usd: Some(1_000_000),
            maker: d(10),
            taker: d(20),
        },
        FeeTier {
            min_volume_usd: 1_000_000,
            max_volume_usd: Some(10_000_000),
            maker: d(8),
            taker: d(18),
        },
        FeeTier {
            min_volume_usd: 10_000_000,
            max_volume_usd: Some(25_000_000),
            maker: d(5),
            taker: d(15),
        },
        FeeTier {
            min_volume_usd: 25_000_000,
            max_volume_usd: Some(50_000_000),
            maker: d(2),
            taker: d(13),
        },
        FeeTier {
            min_volume_usd: 50_000_000,
            max_volume_usd: Some(100_000_000),
            maker: d(2),
            taker: d(12),
        },
        FeeTier {
            min_volume_usd: 100_000_000,
            max_volume_usd: None,
            maker: d(0),
            taker: d(10),
        },
    ]
}

/// The tier a trailing 30-day crypto volume falls in.
pub fn tier_for_volume(volume_usd_30d: u64) -> FeeTier {
    let tiers = crypto_tiers();
    for t in tiers {
        let under_max = match t.max_volume_usd {
            Some(max) => volume_usd_30d < max,
            None => true,
        };
        if volume_usd_30d >= t.min_volume_usd && under_max {
            return t;
        }
    }
    tiers[tiers.len() - 1]
}

/// The rate this platform assumes today.
///
/// A single operator at paper volume never leaves tier 1, and tier 1's taker
/// rate is the one value here that is CORROBORATED: measured 0.25% on
/// 2026-08-06, independently of the documentation, across three round trips.
pub fn assumed_taker_rate() -> Decimal {
    tier_for_volume(0).taker
}

/// Decimal places Alpaca rounds an in-kind crypto fee to. Derived by
/// reconciliation, not documentation: at 9 places, and rounding UP, every one
/// of 68 real `CFEE` rows is reproduced exactly (2026-08-06).
const FEE_SCALE: u32 = 9;

/// The in-kind fee we would EXPECT on a crypto buy of `fill_qty` — the quantity
/// the broker keeps, denominated in the asset bought.
///
/// For comparison against an observed `CFEE` `qty_delta`. Never for subtraction.
///
/// **Rounds UP, at 9 places.** Both halves were measured, and getting either
/// wrong manufactures a phantom anomaly:
///
/// - Rounding up is why a naive `fee / rate` check finds every observed rate
///   slightly ABOVE 0.25% and never below. The broker rounds in its own favour.
/// - Comparing forward (`qty * rate == fee`) rather than backward
///   (`fee / rate == qty`) matters because dividing by 0.0025 AMPLIFIES the
///   9th-place rounding by 400x. A backward check with a sane tolerance
///   rejects perfectly good rows — it reported `XRPUSD` as 0-for-21 and
///   "unexplained" on 2026-08-06, when the rate was right all along and the
///   method was wrong.
pub fn expected_in_kind_fee(fill_qty: Decimal, taker_rate: Decimal) -> Decimal {
    (fill_qty * taker_rate)
        .round_dp_with_strategy(FEE_SCALE, rust_decimal::RoundingStrategy::AwayFromZero)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    /// The corroborated one. Our measured shave and Alpaca's published tier-1
    /// taker rate must agree; if this ever fails, one of the two moved and the
    /// fee assumptions need re-deriving before anything trusts them.
    #[test]
    fn tier_one_taker_matches_the_rate_measured_against_paper() {
        assert_eq!(assumed_taker_rate(), d("0.0025"));

        // Measured 2026-08-06: a 0.0002 buy left 0.0001995 available.
        let measured_shave = d("0.0002") - d("0.0001995");
        assert_eq!(
            expected_in_kind_fee(d("0.0002"), assumed_taker_rate()),
            measured_shave
        );
    }

    /// The other two measured pairs, to the same rate.
    #[test]
    fn the_other_measured_round_trips_match_the_same_rate() {
        for (buy, sell) in [("0.000306621", "0.000305854"), ("0.0005", "0.00049875")] {
            let expected = expected_in_kind_fee(d(buy), assumed_taker_rate());
            let measured = d(buy) - d(sell);
            let diff = (expected - measured).abs();
            assert!(
                diff <= d("0.000000001"),
                "{buy}: expected {expected}, measured {measured}"
            );
        }
    }

    /// Real `CFEE` rows, reproduced EXACTLY by the ceiling rule — one per
    /// symbol, taken from the 68-row reconciliation on 2026-08-06.
    ///
    /// `XRPUSD` is here deliberately. It was reported as 0-for-21 and
    /// "systematic, unexplained" earlier that day by a check that divided
    /// instead of multiplying; the rate was correct throughout. These cases
    /// exist so that mistake cannot be made again silently.
    #[test]
    fn the_ceiling_rule_reproduces_real_fees_exactly() {
        for (buy_qty, charged_fee) in [
            ("0.0002", "0.0000005"),
            ("23.013900395", "0.057534751"),
            ("23.021466135", "0.057553666"),
            ("23.994404121", "0.059986011"),
        ] {
            assert_eq!(
                expected_in_kind_fee(d(buy_qty), assumed_taker_rate()),
                d(charged_fee),
                "buy {buy_qty} must imply fee {charged_fee}"
            );
        }
    }

    /// The rounding direction is load bearing, not cosmetic. Half-up would
    /// under-state this fee by a whole unit in the 9th place, and a check built
    /// on it reports a real row as a mismatch.
    #[test]
    fn rounding_is_up_not_half_up() {
        // 23.021466135 * 0.0025 = 0.0575536653375 -> up: ...666, half-up: ...665
        let fee = expected_in_kind_fee(d("23.021466135"), assumed_taker_rate());
        assert_eq!(fee, d("0.057553666"));
        assert_ne!(fee, d("0.057553665"));
    }

    #[test]
    fn tier_boundaries_are_half_open_on_the_upper_edge() {
        assert_eq!(tier_for_volume(0).taker, d("0.0025"));
        assert_eq!(tier_for_volume(99_999).taker, d("0.0025"));
        // Exactly at the boundary belongs to the NEXT tier, not the one it caps.
        assert_eq!(tier_for_volume(100_000).taker, d("0.0022"));
        assert_eq!(tier_for_volume(500_000).taker, d("0.0020"));
    }

    #[test]
    fn the_top_tier_is_unbounded() {
        let top = tier_for_volume(u64::MAX);
        assert_eq!(top.max_volume_usd, None);
        assert_eq!(top.taker, d("0.0010"));
        assert_eq!(top.maker, Decimal::ZERO);
    }

    /// Every tier must be at least as cheap as the one below it, both sides.
    /// A transcription slip that inverted two rows would otherwise sit unnoticed.
    #[test]
    fn rates_decrease_monotonically_with_volume() {
        let tiers = crypto_tiers();
        for pair in tiers.windows(2) {
            assert!(
                pair[1].taker <= pair[0].taker,
                "taker must not increase with volume: {pair:?}"
            );
            assert!(
                pair[1].maker <= pair[0].maker,
                "maker must not increase with volume: {pair:?}"
            );
        }
    }

    /// Maker is always cheaper than taker — true in every published tier.
    #[test]
    fn maker_is_never_more_expensive_than_taker() {
        for t in crypto_tiers() {
            assert!(t.maker < t.taker, "{t:?}");
        }
    }

    /// The bands must tile the whole range with no gap and no overlap.
    #[test]
    fn tiers_are_contiguous() {
        let tiers = crypto_tiers();
        assert_eq!(tiers[0].min_volume_usd, 0);
        for pair in tiers.windows(2) {
            assert_eq!(
                pair[0].max_volume_usd,
                Some(pair[1].min_volume_usd),
                "gap or overlap between {pair:?}"
            );
        }
    }
}
