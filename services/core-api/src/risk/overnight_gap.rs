//! The overnight gap budget check (`F-11`): does this order's RESULTING
//! position risk more in a p1 overnight gap than the spec's daily-loss kill
//! allows?
//!
//! Pure arithmetic — no clock, no I/O, no principal. The caller decides what a
//! breach *means*: `submit::http` refuses a bot and warns the operator, on the
//! `extended_hours` precedent, because the risk engine judges the order and not
//! the caller.

use rust_decimal::Decimal;

use crate::risk::gap_stats::{GapStat, UnknownReason};

/// The two figures a caller shows the operator. Both are money.
///
/// Reported for a pass as well as a breach: "within budget, and here is by how
/// much" is far more useful than a bare boolean, and it is what lets a warning
/// be actionable rather than alarming.
#[derive(Debug, Clone, PartialEq)]
pub struct GapBudget {
    pub worst_case: Decimal,
    pub budget: Decimal,
    /// Which tail priced `worst_case`.
    pub tail: GapTail,
}

/// The gap distribution tail a verdict was priced on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GapTail {
    /// `p1`: a long (or flat) result, hurt by a downward gap.
    Downside,
    /// `p99`: a short result, hurt by an upward gap.
    Upside,
    /// A short on a row that predates `p99_gap_pct`, priced on `|p1|` as
    /// before #106. Degraded, not absent: the short keeps a gap check until
    /// `gap-stats` reruns, and the caller counts it so the state is visible.
    DownsideStandInForShort,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GapVerdict {
    WithinBudget(GapBudget),
    Breach(GapBudget),
    /// Crypto. A correct, final answer — not an absence of one.
    NotApplicable,
    Unknown(UnknownReason),
}

/// Evaluate the RESULTING net position, not the order in isolation.
///
/// The same order can be safe or unsafe depending on what is already held, so
/// the caller must pass the net position the order would leave behind, not the
/// order quantity. That makes the verdict about the remainder, so an order
/// that REDUCES exposure can still breach: a sell that trims an over-budget
/// long to a smaller over-budget long is a `Breach`. What that means is the
/// caller's: `submit::http::place` allows a reducing breach from every
/// principal and counts it (`submit::gap_gate::reduces`, BACKLOG `F-28`), since
/// refusing it would keep the larger position.
///
/// `daily_loss_kill_pct` is a percentage (5 means 5%), from the spec's
/// `Risk.daily_loss_kill_pct`.
///
/// Direction picks the tail (#106). A long loses on a DOWNWARD gap, so it is
/// judged on `p1_pct` (signed, negative); a short loses on an UPWARD gap, so it
/// is judged on `p99_pct` (signed, positive). A tail pointing the other way
/// costs nothing. Taking `|p1|` for both sides passed a short on an instrument
/// that gaps up far harder than it gaps down.
///
/// A short on a row with no `p99` (written before the column existed) falls
/// back to `|p1|`, the pre-#106 rule, tagged [`GapTail::DownsideStandInForShort`].
/// Treating it as Unknown would ALLOW every short with no gap check at all
/// until someone reran the stats job -- worse than the defect being fixed.
pub fn evaluate(
    net_qty_after: Decimal,
    price: Decimal,
    stat: &GapStat,
    equity: Decimal,
    daily_loss_kill_pct: Decimal,
) -> GapVerdict {
    // Saturating, never `*` (#92): see `evaluate_exposure`.
    evaluate_exposure(
        net_qty_after < Decimal::ZERO,
        net_qty_after.abs().saturating_mul(price.abs()),
        stat,
        equity,
        daily_loss_kill_pct,
    )
}

/// [`evaluate`] for a position whose value is already known: `exposure` is
/// its absolute value in money, and `short` says which tail can hurt it.
///
/// Exists for `F-27`. A limit order's resulting position mixes shares
/// already held, worth the market, with the order's own, bought or sold at
/// its limit, so one quantity times one price cannot value it.
/// `submit::gap_gate::price_position` values each part at its own price.
pub fn evaluate_exposure(
    short: bool,
    exposure: Decimal,
    stat: &GapStat,
    equity: Decimal,
    daily_loss_kill_pct: Decimal,
) -> GapVerdict {
    let (p1_pct, p99_pct) = match stat {
        GapStat::NotApplicable => return GapVerdict::NotApplicable,
        GapStat::Unknown(reason) => return GapVerdict::Unknown(*reason),
        GapStat::Known {
            p1_pct, p99_pct, ..
        } => (*p1_pct, *p99_pct),
    };
    let hundred = Decimal::from(100);
    // The adverse move, as a positive percentage, and the tail it came from.
    let (adverse_pct, tail) = if short {
        match p99_pct {
            Some(p99) => (p99.max(Decimal::ZERO), GapTail::Upside),
            None => (p1_pct.abs(), GapTail::DownsideStandInForShort),
        }
    } else {
        ((-p1_pct).max(Decimal::ZERO), GapTail::Downside)
    };
    //
    // Saturating, never `*` (#92). This runs BEFORE the risk engine, on a
    // quantity nothing has bounded yet, and `Decimal`'s operators panic on
    // overflow: a qty near `Decimal::MAX` killed the handler task instead of
    // reaching `risk::validate`'s clean 422. A product too large to represent
    // is a breach, and saturating at the boundary says exactly that.
    let worst_case = exposure.abs().saturating_mul(adverse_pct / hundred);
    let budget = equity.saturating_mul(daily_loss_kill_pct / hundred);
    let figures = GapBudget {
        worst_case,
        budget,
        tail,
    };
    if worst_case > budget {
        GapVerdict::Breach(figures)
    } else {
        GapVerdict::WithinBudget(figures)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn d(s: &str) -> Decimal {
        Decimal::from_str_exact(s).unwrap()
    }

    /// SOXL's measured p1, from two years of SIP daily bars (`F-11`). The p99
    /// is illustrative; it is not read by any long-side assertion.
    fn soxl() -> GapStat {
        GapStat::Known {
            p1_pct: d("-14.44"),
            p99_pct: Some(d("11.2")),
            sample_count: 500,
        }
    }

    /// The review's shape (#106): an instrument that gaps up far harder than
    /// it gaps down, like an inverse ETF.
    fn gaps_up_hard() -> GapStat {
        GapStat::Known {
            p1_pct: d("-8"),
            p99_pct: Some(d("20")),
            sample_count: 500,
        }
    }

    fn tails(p1: Decimal, p99: Option<Decimal>) -> GapStat {
        GapStat::Known {
            p1_pct: p1,
            p99_pct: p99,
            sample_count: 500,
        }
    }

    #[test]
    fn the_live_soxl_position_is_within_budget() {
        // The position actually held on 2026-09-03: 10 shares at ~$106, against
        // $32,214 equity and a 5% daily kill.
        let v = evaluate(d("10"), d("106"), &soxl(), d("32214"), d("5"));
        match v {
            GapVerdict::WithinBudget(b) => {
                assert_eq!(b.worst_case, d("153.064"));
                assert_eq!(b.budget, d("1610.70"));
            }
            other => panic!("expected WithinBudget, got {other:?}"),
        }
    }

    #[test]
    fn a_large_position_breaches() {
        let v = evaluate(d("120"), d("106"), &soxl(), d("32214"), d("5"));
        assert!(matches!(v, GapVerdict::Breach(_)), "got {v:?}");
    }

    #[test]
    fn an_unrepresentable_position_is_a_breach_not_a_panic() {
        // #92: the review's exact quantity, at SOXL's price and p1.
        let v = evaluate(Decimal::MAX, d("106"), &soxl(), d("32214"), d("5"));
        match v {
            GapVerdict::Breach(b) => assert!(b.worst_case > b.budget),
            other => panic!("expected Breach, got {other:?}"),
        }
        let short = evaluate(Decimal::MIN, d("106"), &soxl(), d("32214"), d("5"));
        assert!(matches!(short, GapVerdict::Breach(_)), "got {short:?}");
    }

    #[test]
    fn a_short_is_judged_on_the_upside_tail() {
        // 200 x $50 = $10,000 short. Budget 5% of $32,214 = $1,610.70.
        // A +20% gap costs $2,000: a breach. The downside tail (-8%, $800)
        // would have passed it.
        match evaluate(d("-200"), d("50"), &gaps_up_hard(), d("32214"), d("5")) {
            GapVerdict::Breach(b) => assert_eq!(b.worst_case, d("2000")),
            other => panic!("expected Breach on the upside tail, got {other:?}"),
        }
    }

    #[test]
    fn a_long_is_judged_on_the_downside_tail() {
        match evaluate(d("200"), d("50"), &gaps_up_hard(), d("32214"), d("5")) {
            GapVerdict::WithinBudget(b) => assert_eq!(b.worst_case, d("800")),
            other => panic!("expected WithinBudget on the downside tail, got {other:?}"),
        }
    }

    #[test]
    fn a_tail_pointing_the_other_way_costs_nothing() {
        // Never gapped down: a long has no downside tail to lose on.
        let only_up = tails(d("0.5"), Some(d("20")));
        match evaluate(d("200"), d("50"), &only_up, d("32214"), d("5")) {
            GapVerdict::WithinBudget(b) => assert_eq!(b.worst_case, Decimal::ZERO),
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn a_short_on_a_row_without_p99_is_still_judged_on_the_downside_magnitude() {
        // A row from before the column: shorts keep the pre-#106 check rather
        // than going unchecked, and say so.
        let old_row = tails(d("-14.44"), None);
        match evaluate(d("-120"), d("106"), &old_row, d("32214"), d("5")) {
            GapVerdict::Breach(b) => {
                // 120 x 106 x 14.44% = 1836.7680 > 1610.70
                assert_eq!(b.worst_case, d("1836.7680"));
                assert_eq!(b.tail, GapTail::DownsideStandInForShort);
            }
            other => panic!("a short must not go unchecked, got {other:?}"),
        }
        match evaluate(d("-10"), d("106"), &old_row, d("32214"), d("5")) {
            GapVerdict::WithinBudget(b) => assert_eq!(b.tail, GapTail::DownsideStandInForShort),
            other => panic!("got {other:?}"),
        }
        match evaluate(d("120"), d("106"), &old_row, d("32214"), d("5")) {
            GapVerdict::Breach(b) => assert_eq!(b.tail, GapTail::Downside),
            other => panic!("a long is judged as before, got {other:?}"),
        }
    }

    #[test]
    fn a_flat_result_never_breaches() {
        assert!(matches!(
            evaluate(Decimal::ZERO, d("106"), &soxl(), d("32214"), d("5")),
            GapVerdict::WithinBudget(_)
        ));
    }

    #[test]
    fn unknown_propagates_and_is_never_within_budget() {
        let v = evaluate(
            d("100000"),
            d("106"),
            &GapStat::Unknown(UnknownReason::NoRow),
            d("32214"),
            d("5"),
        );
        assert_eq!(v, GapVerdict::Unknown(UnknownReason::NoRow));
        assert!(
            !matches!(v, GapVerdict::WithinBudget(_)),
            "an unmeasured instrument must never report as within budget"
        );
    }

    #[test]
    fn crypto_is_not_applicable() {
        let v = evaluate(
            d("100000"),
            d("106"),
            &GapStat::NotApplicable,
            d("32214"),
            d("5"),
        );
        assert_eq!(v, GapVerdict::NotApplicable);
    }

    proptest! {
        /// Growing the position can never turn a breach back into a pass.
        #[test]
        fn worst_case_is_monotonic_in_quantity(a in 1i64..10_000, b in 1i64..10_000) {
            let (small, large) = if a <= b { (a, b) } else { (b, a) };
            let vs = evaluate(Decimal::from(small), d("106"), &soxl(), d("32214"), d("5"));
            let vl = evaluate(Decimal::from(large), d("106"), &soxl(), d("32214"), d("5"));
            if matches!(vs, GapVerdict::Breach(_)) {
                prop_assert!(matches!(vl, GapVerdict::Breach(_)));
            }
        }

        /// An instrument that never gaps can never breach, at any size.
        #[test]
        fn a_zero_gap_never_breaches(qty in 1i64..1_000_000) {
            let flat = tails(Decimal::ZERO, Some(Decimal::ZERO));
            let v = evaluate(Decimal::from(qty), d("106"), &flat, d("32214"), d("5"));
            prop_assert!(matches!(v, GapVerdict::WithinBudget(_)));
            let v = evaluate(Decimal::from(-qty), d("106"), &flat, d("32214"), d("5"));
            prop_assert!(matches!(v, GapVerdict::WithinBudget(_)));
        }

        /// A long is judged only on the downside tail and a short only on the
        /// upside tail: changing the other tail never moves the verdict (#106).
        #[test]
        fn each_side_reads_only_its_own_tail(
            qty in 1i64..10_000,
            p1 in -5_000i64..0,
            p99 in 0i64..5_000,
            other in -5_000i64..5_000,
        ) {
            let (p1, p99, other) = (
                Decimal::new(p1, 2),
                Decimal::new(p99, 2),
                Decimal::new(other, 2),
            );
            let q = Decimal::from(qty);
            prop_assert_eq!(
                evaluate(q, d("106"), &tails(p1, Some(p99)), d("32214"), d("5")),
                evaluate(q, d("106"), &tails(p1, Some(other)), d("32214"), d("5"))
            );
            prop_assert_eq!(
                evaluate(-q, d("106"), &tails(p1, Some(p99)), d("32214"), d("5")),
                evaluate(-q, d("106"), &tails(other, Some(p99)), d("32214"), d("5"))
            );
        }

        /// The loss a gap can cause is never negative, whichever way the tails
        /// point.
        #[test]
        fn worst_case_is_never_negative(
            qty in -10_000i64..10_000,
            p1 in -5_000i64..5_000,
            p99 in -5_000i64..5_000,
        ) {
            let stat = tails(Decimal::new(p1, 2), Some(Decimal::new(p99, 2)));
            match evaluate(Decimal::from(qty), d("106"), &stat, d("32214"), d("5")) {
                GapVerdict::WithinBudget(b) | GapVerdict::Breach(b) => {
                    prop_assert!(b.worst_case >= Decimal::ZERO)
                }
                other => prop_assert!(false, "unexpected {:?}", other),
            }
        }
    }
}
