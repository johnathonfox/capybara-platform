//! The order ticket's recomputed review numbers.
//!
//! The legacy lesson (docs/legacy/LESSONS.md): **never trust stated numbers.**
//! The review panel does not echo what the operator typed — it shows risk per
//! unit, reward per unit, a risk/reward ratio, an estimated notional, and a
//! worst-case loss recomputed here from the prices that are actually about to
//! be sent.
//!
//! # This module is a SIBLING of `crates/promotion/src/geometry.rs`, not a child
//!
//! Do not unify them. They share a principle (recompute, never trust) and
//! nothing else:
//!
//! - `promotion::geometry` recomputes from a strategy spec's **percentages**
//!   (`Exit.stop_loss_pct`, `Exit.take_profit_pct`), and is **deliberately
//!   side-symmetric**: its test `short_and_long_specs_recompute_identically`
//!   proves a long and a short with identical percentages produce
//!   byte-identical metrics, because a percentage move is direction-free.
//! - This module recomputes from **absolute prices** (`limit_price`,
//!   `take_profit.limit_price`, `stop_loss.stop_price`), where direction is
//!   everything: entry 100 / target 110 / stop 95 is a sane long and an
//!   inverted short. core-api's own side-aware check
//!   (`risk/validate.rs:215-242`) is the server-side proof.
//!
//! Merging them would either break the promotion gate's symmetry invariant or
//! put the wrong sign on the ticket's risk/reward. The test
//! `identical_absolute_prices_do_not_recompute_identically_for_a_long_and_a_short`
//! below is the guard rail, and it fails on purpose.
//!
//! # Money
//!
//! Every value here is a `rust_decimal::Decimal`, never an `f64` (CLAUDE.md
//! principle #4). These decimals exist **only to be displayed**: nothing
//! computed in this module is ever written back into
//! [`crate::order::request::OrderRequest`], which carries the operator's own
//! digits verbatim.

use std::str::FromStr;

use contracts::ws::OrderSide;
use rust_decimal::Decimal;

/// Parse a money string the way core-api's risk engine parses the *shape* of
/// one (`risk/validate.rs::money_str`, lines 25-33): plain `Decimal::from_str`,
/// no trimming, no exactness check. That is only half of the server's check —
/// `money_str` also classifies zero and negative values as `Bad`, and this
/// function does not: `parse_money("0")` and `parse_money("-3")` both return
/// `Some` (pinned by `parse_money_matches_the_servers_parser` below).
/// Rejecting non-positive money is the caller's responsibility, exactly as it
/// is a separate step on the server (`money_str`'s `d > Decimal::ZERO` guard
/// is not part of the parse itself).
///
/// Matching the server's `from_str` behavior is a correctness requirement,
/// not tidiness. A stricter parser here (say `from_str_exact`, which errors
/// past 28 decimal places instead of rounding) would reject values the server
/// accepts, and a client that blocks a legitimate order is worse than one
/// that lets a bad order cost a round trip.
///
/// Whitespace is *not* trimmed here. The caller trims once, where the string
/// destined for the wire is built ([`crate::order::ticket::to_request`]), so
/// validation and the wire always see the same bytes.
pub fn parse_money(raw: &str) -> Option<Decimal> {
    Decimal::from_str(raw).ok()
}

/// The three absolute prices a bracket's geometry is computed from.
///
/// `entry` is the price the operator can actually name: the limit price for a
/// `limit`/`stop_limit` order, or the stop price for a `stop`. A `market`
/// order has no such price, so it has no geometry — see
/// [`crate::order::state::review`], which produces `None` rather than
/// inventing a reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BracketPrices {
    pub entry: Decimal,
    pub take_profit: Decimal,
    pub stop_loss: Decimal,
}

/// Review numbers derived from [`BracketPrices`]. Every field is
/// direction-dependent; see the module doc.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecomputedGeometry {
    /// Distance from entry to the stop, **signed in the direction of the
    /// trade**. Negative means the stop is on the wrong side of the entry,
    /// which is shown rather than hidden.
    pub risk_per_unit: Decimal,
    /// Distance from entry to the target, signed the same way.
    pub reward_per_unit: Decimal,
    /// `reward / risk`, or `None` when risk OR reward is zero or negative.
    /// `None` is deliberate: `Decimal` division by zero panics, and a ratio
    /// computed from a negative risk or a negative reward renders as a
    /// negative number an operator could misread as "small risk" — negating
    /// two negatives back into a positive-looking ratio would be worse still.
    pub risk_reward: Option<Decimal>,
    /// True when the legs are on the wrong sides for this direction. Mirrors
    /// core-api's `bracket_legs` check exactly, including treating equal legs
    /// as inverted: `buy` needs `take_profit > stop_loss`, `sell` needs
    /// `take_profit < stop_loss`.
    ///
    /// This is a check on the two legs relative to EACH OTHER; it says
    /// nothing about `entry`. See [`Self::entry_outside_bracket`] for the
    /// entry-relative check.
    pub inverted: bool,
    /// True when `entry` itself is not strictly between the legs, even if
    /// `take_profit` and `stop_loss` are correctly ordered relative to each
    /// other (so `inverted` is `false`). Concretely: `risk_per_unit <= 0` or
    /// `reward_per_unit <= 0`. An entry priced outside its own bracket — e.g.
    /// a buy with `entry` above its own `take_profit` — is exactly the case
    /// that made [`Self::risk_reward`] silently render a negative ratio
    /// before this field existed; now it is surfaced instead of merely
    /// suppressed.
    pub entry_outside_bracket: bool,
}

/// `a - b`, clamped to [`Decimal::MIN`]/[`Decimal::MAX`] instead of panicking.
///
/// `rust_decimal`'s `-` operator is `expect`-based and panics on overflow
/// ("Subtraction overflowed"), and `parse_money` accepts operator input up to
/// `Decimal::MAX` unbounded — so a pasted or fat-fingered price can reach this
/// subtraction with nothing upstream having rejected it. A panic on a render
/// path takes the whole screen down mid-order (the same reasoning
/// `recompute`'s `checked_div` already applies to division), so this clamps
/// to the boundary in the true difference's direction instead. Total: every
/// input pair produces a `Decimal`, never a panic.
fn saturating_sub(a: Decimal, b: Decimal) -> Decimal {
    a.checked_sub(b)
        .unwrap_or(if a >= b { Decimal::MAX } else { Decimal::MIN })
}

/// `a * b`, clamped the same way [`saturating_sub`] clamps subtraction
/// (`rust_decimal`'s `*` panics with "Multiplication overflowed" on
/// overflow).
fn saturating_mul(a: Decimal, b: Decimal) -> Decimal {
    a.checked_mul(b).unwrap_or_else(|| {
        let same_sign = (a >= Decimal::ZERO) == (b >= Decimal::ZERO);
        if same_sign {
            Decimal::MAX
        } else {
            Decimal::MIN
        }
    })
}

/// Recompute a bracket's geometry for one side.
pub fn recompute(side: OrderSide, p: &BracketPrices) -> RecomputedGeometry {
    let (risk_per_unit, reward_per_unit) = match side {
        OrderSide::Buy => (
            saturating_sub(p.entry, p.stop_loss),
            saturating_sub(p.take_profit, p.entry),
        ),
        OrderSide::Sell => (
            saturating_sub(p.stop_loss, p.entry),
            saturating_sub(p.entry, p.take_profit),
        ),
    };
    let inverted = match side {
        OrderSide::Buy => p.take_profit <= p.stop_loss,
        OrderSide::Sell => p.take_profit >= p.stop_loss,
    };
    // An entry priced outside its own bracket: the legs can be correctly
    // ordered relative to each other (inverted == false) while entry itself
    // sits beyond one of them, e.g. a buy whose entry is above its own
    // take_profit. risk_per_unit <= 0 or reward_per_unit <= 0 catches both
    // that case and the plain negative-risk/zero-width-stop cases above.
    let entry_outside_bracket = risk_per_unit <= Decimal::ZERO || reward_per_unit <= Decimal::ZERO;
    let risk_reward = if risk_per_unit > Decimal::ZERO && reward_per_unit > Decimal::ZERO {
        reward_per_unit.checked_div(risk_per_unit)
    } else {
        None
    };
    RecomputedGeometry {
        risk_per_unit,
        reward_per_unit,
        risk_reward,
        inverted,
        entry_outside_bracket,
    }
}

/// Worst case at the stop, for the whole position. Signed the same way
/// [`RecomputedGeometry::risk_per_unit`] is.
pub fn max_loss(risk_per_unit: Decimal, qty: Decimal) -> Decimal {
    saturating_mul(risk_per_unit, qty)
}

/// Names the actual reason [`RecomputedGeometry::risk_reward`] is `None`.
///
/// **Review finding 2 (final whole-branch review).** The review panel used to
/// hard-code a single explanation for every `None` case: "stop is at or
/// through the entry price". That is FALSE whenever the entry is on the
/// wrong side of its own take-profit while the stop is perfectly fine — e.g.
/// a buy with `entry` above its own `take_profit` (see
/// `buy_entry_priced_above_its_own_target_yields_no_ratio_and_is_flagged`
/// above: `risk_per_unit` is a healthy `105` and only `reward_per_unit` is
/// negative). An operator reading "stop is the problem" in that case is being
/// told the wrong number to go fix.
///
/// [`recompute`] only sets `risk_reward` to `None` when `risk_per_unit <= 0`
/// or `reward_per_unit <= 0` (or both), so this function's four arms are
/// exhaustive over every case that actually reaches it; the fourth exists
/// only so the function is total rather than partial for a caller outside
/// that contract, not because it is expected to fire.
pub fn risk_reward_unavailable_reason(g: &RecomputedGeometry) -> &'static str {
    match (
        g.risk_per_unit <= Decimal::ZERO,
        g.reward_per_unit <= Decimal::ZERO,
    ) {
        (true, true) => {
            "both the stop-loss and the take-profit are on the wrong side of the entry price"
        }
        (true, false) => "the stop is at or through the entry price",
        (false, true) => "the take-profit is at or through the entry price, not the stop",
        (false, false) => "risk/reward is unavailable for this bracket",
    }
}

/// `qty * reference_price`. Advisory only: the server estimates notional the
/// same way (`risk/validate.rs::size_limits`) but with a richer reference-price
/// precedence that includes the live quote's higher side, which the browser does not
/// have. A number shown here can therefore differ from the one the server's
/// size caps are applied to, and it is labelled "estimated" in the UI for
/// exactly that reason.
pub fn estimated_notional(qty: Decimal, reference: Decimal) -> Decimal {
    saturating_mul(qty, reference)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// web-ui does not depend on `rust_decimal_macros`, so there is no `dec!`.
    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).expect("a decimal")
    }

    fn long_prices() -> BracketPrices {
        BracketPrices {
            entry: d("100"),
            take_profit: d("110"),
            stop_loss: d("95"),
        }
    }

    #[test]
    fn a_long_bracket_recomputes_risk_reward_and_ratio() {
        let g = recompute(OrderSide::Buy, &long_prices());
        assert_eq!(g.risk_per_unit, d("5"));
        assert_eq!(g.reward_per_unit, d("10"));
        assert_eq!(g.risk_reward, Some(d("2")));
        assert!(!g.inverted);
    }

    #[test]
    fn a_short_bracket_recomputes_the_mirror_image() {
        // The same shape, flipped: entry 100, target BELOW at 90, stop ABOVE
        // at 105.
        let g = recompute(
            OrderSide::Sell,
            &BracketPrices {
                entry: d("100"),
                take_profit: d("90"),
                stop_loss: d("105"),
            },
        );
        assert_eq!(g.risk_per_unit, d("5"));
        assert_eq!(g.reward_per_unit, d("10"));
        assert_eq!(g.risk_reward, Some(d("2")));
        assert!(!g.inverted);
    }

    #[test]
    fn identical_absolute_prices_do_not_recompute_identically_for_a_long_and_a_short() {
        // THE SIBLING TEST. crates/promotion/src/geometry.rs has the exact
        // opposite invariant: `short_and_long_specs_recompute_identically`
        // proves a long and a short with the same PERCENTAGES produce
        // byte-identical metrics, because a percentage move is direction-free.
        // Absolute prices are not. If someone ever "unifies" these two
        // modules, this assertion is what fails first — and it is failing on
        // purpose.
        let p = long_prices();
        let as_long = recompute(OrderSide::Buy, &p);
        let as_short = recompute(OrderSide::Sell, &p);
        assert_ne!(as_long, as_short);
        // Concretely: the same triple is a sane long and an inverted short.
        assert!(!as_long.inverted);
        assert!(as_short.inverted);
        assert_eq!(as_short.risk_per_unit, d("-5"));
        assert_eq!(as_short.reward_per_unit, d("-10"));
    }

    #[test]
    fn inverted_geometry_is_flagged_per_side_matching_the_servers_rule() {
        // core-api risk/validate.rs:215-242 — buy requires take_profit >
        // stop_loss, sell requires take_profit < stop_loss. Equality counts
        // as inverted on both sides there, so it does here.
        let inverted_long = recompute(
            OrderSide::Buy,
            &BracketPrices {
                entry: d("100"),
                take_profit: d("90"),
                stop_loss: d("95"),
            },
        );
        assert!(inverted_long.inverted);

        let equal_legs = recompute(
            OrderSide::Buy,
            &BracketPrices {
                entry: d("100"),
                take_profit: d("95"),
                stop_loss: d("95"),
            },
        );
        assert!(equal_legs.inverted);

        let inverted_short = recompute(
            OrderSide::Sell,
            &BracketPrices {
                entry: d("100"),
                take_profit: d("110"),
                stop_loss: d("105"),
            },
        );
        assert!(inverted_short.inverted);
    }

    #[test]
    fn a_zero_width_stop_yields_no_ratio_instead_of_panicking() {
        // Decimal division by zero PANICS. A stop at the entry price is a
        // thing an operator can type, and a panic on a render path takes the
        // whole screen down mid-order.
        let g = recompute(
            OrderSide::Buy,
            &BracketPrices {
                entry: d("100"),
                take_profit: d("110"),
                stop_loss: d("100"),
            },
        );
        assert_eq!(g.risk_per_unit, d("0"));
        assert_eq!(g.risk_reward, None);
    }

    #[test]
    fn a_negative_risk_yields_no_ratio_rather_than_a_misleading_one() {
        // Stop on the wrong side of entry. A ratio computed from a negative
        // risk would render as a negative number an operator might read as
        // "small risk". Better to show nothing and let `inverted` and the raw
        // per-unit numbers speak.
        let g = recompute(
            OrderSide::Buy,
            &BracketPrices {
                entry: d("100"),
                take_profit: d("110"),
                stop_loss: d("105"),
            },
        );
        assert_eq!(g.risk_per_unit, d("-5"));
        assert_eq!(g.risk_reward, None);
    }

    // ---- entry priced outside its own bracket legs (review finding 1) ----
    //
    // `inverted` only compares take_profit against stop_loss, so an entry
    // priced beyond one of its own legs slips through it: the legs are still
    // correctly ordered relative to EACH OTHER, but entry itself is not
    // between them. That made `risk_reward` render as a small-looking
    // negative ratio. Both a negative-ratio repro from the review and two
    // positive controls (the already-correct directions) are pinned here so
    // a future change cannot flip the sign of either check.

    #[test]
    fn buy_entry_priced_above_its_own_target_yields_no_ratio_and_is_flagged() {
        // entry=200 sits ABOVE take_profit=110, which is itself above
        // stop_loss=95 — so take_profit > stop_loss and `inverted` sees
        // nothing wrong. But reward_per_unit is negative because entry is on
        // the wrong side of the target.
        let g = recompute(
            OrderSide::Buy,
            &BracketPrices {
                entry: d("200"),
                take_profit: d("110"),
                stop_loss: d("95"),
            },
        );
        assert_eq!(g.risk_per_unit, d("105"));
        assert_eq!(g.reward_per_unit, d("-90"));
        assert_eq!(g.risk_reward, None);
        assert!(!g.inverted);
        assert!(g.entry_outside_bracket);
    }

    #[test]
    fn sell_entry_priced_below_its_own_target_yields_no_ratio_and_is_flagged() {
        // entry=80 sits BELOW take_profit=90, which is itself below
        // stop_loss=105 — so take_profit < stop_loss and `inverted` sees
        // nothing wrong. But reward_per_unit is negative because entry is on
        // the wrong side of the target.
        let g = recompute(
            OrderSide::Sell,
            &BracketPrices {
                entry: d("80"),
                take_profit: d("90"),
                stop_loss: d("105"),
            },
        );
        assert_eq!(g.risk_per_unit, d("25"));
        assert_eq!(g.reward_per_unit, d("-10"));
        assert_eq!(g.risk_reward, None);
        assert!(!g.inverted);
        assert!(g.entry_outside_bracket);
    }

    #[test]
    fn buy_with_entry_correctly_between_its_legs_is_not_flagged() {
        // Positive control for `buy_entry_priced_above_its_own_target_...`.
        let g = recompute(OrderSide::Buy, &long_prices());
        assert_eq!(g.risk_reward, Some(d("2")));
        assert!(!g.entry_outside_bracket);
    }

    #[test]
    fn sell_with_entry_correctly_between_its_legs_is_not_flagged() {
        // Positive control for `sell_entry_priced_below_its_own_target_...`.
        let g = recompute(
            OrderSide::Sell,
            &BracketPrices {
                entry: d("100"),
                take_profit: d("90"),
                stop_loss: d("105"),
            },
        );
        assert_eq!(g.risk_reward, Some(d("2")));
        assert!(!g.entry_outside_bracket);
    }

    // ---- naming the ACTUAL reason risk_reward is unavailable (review finding 2) ----

    #[test]
    fn the_reason_names_the_stop_when_only_the_stop_is_bad() {
        // A negative risk with a perfectly fine reward -- the ORIGINAL case
        // this fallback text was written for.
        let g = recompute(
            OrderSide::Buy,
            &BracketPrices {
                entry: d("100"),
                take_profit: d("110"),
                stop_loss: d("105"),
            },
        );
        assert_eq!(g.risk_reward, None);
        let reason = risk_reward_unavailable_reason(&g);
        assert!(reason.contains("stop"), "{reason}");
        assert!(!reason.contains("take-profit"), "{reason}");
    }

    #[test]
    fn the_reason_names_the_target_not_the_stop_when_only_the_target_is_bad() {
        // buy_entry_priced_above_its_own_target: risk_per_unit=105 (the stop
        // is FINE), reward_per_unit=-90 (the target is on the wrong side).
        // The old hard-coded text would have blamed the stop here, which is
        // false -- this is the exact bug the finding names.
        let g = recompute(
            OrderSide::Buy,
            &BracketPrices {
                entry: d("200"),
                take_profit: d("110"),
                stop_loss: d("95"),
            },
        );
        assert_eq!(g.risk_per_unit, d("105"));
        assert!(g.risk_per_unit > Decimal::ZERO, "the stop itself is fine");
        assert_eq!(g.risk_reward, None);
        let reason = risk_reward_unavailable_reason(&g);
        assert!(reason.contains("take-profit"), "{reason}");
        assert!(
            !reason.contains("stop is"),
            "must not blame the stop when it is fine: {reason}"
        );
    }

    #[test]
    fn the_reason_names_both_legs_when_both_are_bad() {
        let g = recompute(
            OrderSide::Buy,
            &BracketPrices {
                entry: d("100"),
                take_profit: d("100"),
                stop_loss: d("100"),
            },
        );
        assert_eq!(g.risk_per_unit, d("0"));
        assert_eq!(g.reward_per_unit, d("0"));
        let reason = risk_reward_unavailable_reason(&g);
        assert!(reason.contains("stop-loss"), "{reason}");
        assert!(reason.contains("take-profit"), "{reason}");
    }

    #[test]
    fn the_reason_for_the_mirrored_short_case_also_names_the_target() {
        // sell_entry_priced_below_its_own_target's mirror image.
        let g = recompute(
            OrderSide::Sell,
            &BracketPrices {
                entry: d("80"),
                take_profit: d("90"),
                stop_loss: d("105"),
            },
        );
        assert_eq!(g.risk_per_unit, d("25"));
        assert!(g.risk_per_unit > Decimal::ZERO, "the stop itself is fine");
        let reason = risk_reward_unavailable_reason(&g);
        assert!(reason.contains("take-profit"), "{reason}");
        assert!(!reason.contains("stop is"), "{reason}");
    }

    #[test]
    fn max_loss_and_estimated_notional_scale_by_quantity() {
        assert_eq!(max_loss(d("5"), d("10")), d("50"));
        assert_eq!(max_loss(d("0.5"), d("0.001")), d("0.0005"));
        assert_eq!(estimated_notional(d("10"), d("100.26")), d("1002.60"));
    }

    #[test]
    fn max_loss_preserves_the_sign_of_a_non_positive_risk() {
        // Every assertion above uses a positive risk; a stray `.abs()` in
        // `max_loss` would pass unnoticed. A non-positive risk (entry priced
        // at or beyond the stop — see `entry_outside_bracket`) must scale
        // straight through, sign included, not clamp to zero or flip sign.
        assert_eq!(max_loss(d("-5"), d("10")), d("-50"));
        assert_eq!(max_loss(d("0"), d("10")), d("0"));
    }

    #[test]
    fn parse_money_matches_the_servers_parser() {
        // core-api risk/validate.rs:25-33 uses Decimal::from_str with no
        // trimming and no exactness check. Being STRICTER here would reject
        // values the server accepts -- a false reject, which blocks a
        // legitimate trade.
        assert_eq!(parse_money("100"), Some(d("100")));
        assert_eq!(parse_money("0.00010000"), Some(d("0.00010000")));
        assert_eq!(parse_money("-3"), Some(d("-3")));
        assert_eq!(parse_money("0"), Some(d("0")));
        assert_eq!(parse_money(""), None);
        assert_eq!(parse_money("abc"), None);
        assert_eq!(parse_money("1,000"), None);
        // No trimming: the caller trims once, at the point the string is
        // built, so validation and the wire see the same bytes.
        assert_eq!(parse_money(" 100"), None);
    }

    // ---- totality: no input, however absurd, may panic (review finding 2) ----

    #[test]
    fn extreme_prices_saturate_instead_of_panicking() {
        // rust_decimal's `-` is expect-based and panics on overflow
        // ("Subtraction overflowed"). `parse_money` accepts values up to
        // `Decimal::MAX` with nothing upstream bounding them, so entry at
        // MAX and stop_loss at MIN is a reachable operator input: the true
        // difference (entry - stop_loss = 2 * MAX) is unrepresentable. The
        // module must not panic — it saturates the per-unit values to the
        // boundary instead, and the resulting ratio is a non-computable
        // `None` (reward_per_unit lands at exactly zero here) rather than a
        // panic or a fabricated number.
        let g = recompute(
            OrderSide::Buy,
            &BracketPrices {
                entry: Decimal::MAX,
                take_profit: Decimal::MAX,
                stop_loss: Decimal::MIN,
            },
        );
        assert_eq!(g.risk_per_unit, Decimal::MAX);
        assert_eq!(g.reward_per_unit, Decimal::ZERO);
        assert_eq!(g.risk_reward, None);
        assert!(g.entry_outside_bracket);
    }

    #[test]
    fn extreme_quantities_saturate_max_loss_and_notional_instead_of_panicking() {
        // rust_decimal's `*` is expect-based and panics on overflow
        // ("Multiplication overflowed").
        assert_eq!(max_loss(Decimal::MAX, Decimal::from(2)), Decimal::MAX);
        assert_eq!(
            estimated_notional(Decimal::MAX, Decimal::from(2)),
            Decimal::MAX
        );
        assert_eq!(max_loss(Decimal::MIN, Decimal::from(2)), Decimal::MIN);
    }

    use proptest::prelude::*;

    prop_compose! {
        // Mantissa across the full i64 range at every representable scale.
        // This does not by itself reach Decimal::MAX/MIN (i64's range is far
        // smaller), but combined with the explicit boundary tests above it
        // proves totality holds broadly, not just at one hand-picked point.
        fn arb_decimal()(mantissa in any::<i64>(), scale in 0u32..=28) -> Decimal {
            Decimal::new(mantissa, scale)
        }
    }

    proptest! {
        // recompute must never panic for any triple of prices, on either side.
        #[test]
        fn recompute_never_panics(
            entry in arb_decimal(),
            take_profit in arb_decimal(),
            stop_loss in arb_decimal(),
            buy in any::<bool>(),
        ) {
            let side = if buy { OrderSide::Buy } else { OrderSide::Sell };
            let p = BracketPrices { entry, take_profit, stop_loss };
            let _ = recompute(side, &p);
        }

        // max_loss and estimated_notional must never panic for any pair.
        #[test]
        fn max_loss_and_estimated_notional_never_panic(a in arb_decimal(), b in arb_decimal()) {
            let _ = max_loss(a, b);
            let _ = estimated_notional(a, b);
        }
    }
}
