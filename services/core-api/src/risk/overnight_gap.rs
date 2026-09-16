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
/// An order that reduces exposure can never breach, and the same order can be
/// safe or unsafe depending on what is already held — so the caller must pass
/// the net position the order would leave behind, not the order quantity.
///
/// `daily_loss_kill_pct` is a percentage (5 means 5%), from the spec's
/// `Risk.daily_loss_kill_pct`. `p1_pct` is signed and negative for a downward
/// gap, so its magnitude is what matters here.
pub fn evaluate(
    net_qty_after: Decimal,
    price: Decimal,
    stat: &GapStat,
    equity: Decimal,
    daily_loss_kill_pct: Decimal,
) -> GapVerdict {
    let p1_pct = match stat {
        GapStat::NotApplicable => return GapVerdict::NotApplicable,
        GapStat::Unknown(reason) => return GapVerdict::Unknown(*reason),
        GapStat::Known { p1_pct, .. } => *p1_pct,
    };
    let hundred = Decimal::from(100);
    // Absolute quantity: a gap hurts a short exactly as it hurts a long, and
    // the risk engine's only net rule is about crossing zero, not direction.
    //
    // Saturating, never `*` (#92). This runs BEFORE the risk engine, on a
    // quantity nothing has bounded yet, and `Decimal`'s operators panic on
    // overflow: a qty near `Decimal::MAX` killed the handler task instead of
    // reaching `risk::validate`'s clean 422. A product too large to represent
    // is a breach, and saturating at the boundary says exactly that.
    let worst_case = net_qty_after
        .abs()
        .saturating_mul(price.abs())
        .saturating_mul(p1_pct.abs() / hundred);
    let budget = equity.saturating_mul(daily_loss_kill_pct / hundred);
    let figures = GapBudget { worst_case, budget };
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

    /// SOXL's measured p1, from two years of SIP daily bars (`F-11`).
    fn soxl() -> GapStat {
        GapStat::Known {
            p1_pct: d("-14.44"),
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
    fn a_short_is_judged_on_absolute_size() {
        let long = evaluate(d("120"), d("106"), &soxl(), d("32214"), d("5"));
        let short = evaluate(d("-120"), d("106"), &soxl(), d("32214"), d("5"));
        assert_eq!(long, short, "gap risk does not care about direction");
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
            let flat = GapStat::Known { p1_pct: Decimal::ZERO, sample_count: 500 };
            let v = evaluate(Decimal::from(qty), d("106"), &flat, d("32214"), d("5"));
            prop_assert!(matches!(v, GapVerdict::WithinBudget(_)));
        }

        /// Direction never changes the verdict.
        #[test]
        fn sign_of_quantity_is_irrelevant(qty in 1i64..10_000) {
            let long = evaluate(Decimal::from(qty), d("106"), &soxl(), d("32214"), d("5"));
            let short = evaluate(Decimal::from(-qty), d("106"), &soxl(), d("32214"), d("5"));
            prop_assert_eq!(long, short);
        }
    }
}
