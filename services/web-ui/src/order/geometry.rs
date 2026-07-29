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

/// Parse a money string exactly the way core-api's risk engine does
/// (`risk/validate.rs::money_str`, lines 25-33): plain `Decimal::from_str`,
/// no trimming, no exactness check.
///
/// Matching the server's parser is a correctness requirement, not tidiness. A
/// stricter parser here (say `from_str_exact`, which errors past 28 decimal
/// places instead of rounding) would reject values the server accepts, and a
/// client that blocks a legitimate order is worse than one that lets a bad
/// order cost a round trip.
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
    /// `reward / risk`, or `None` when risk is zero or negative. `None` is
    /// deliberate: `Decimal` division by zero panics, and a ratio computed
    /// from a negative risk renders as a negative number an operator could
    /// misread as "small risk".
    pub risk_reward: Option<Decimal>,
    /// True when the legs are on the wrong sides for this direction. Mirrors
    /// core-api's `bracket_legs` check exactly, including treating equal legs
    /// as inverted: `buy` needs `take_profit > stop_loss`, `sell` needs
    /// `take_profit < stop_loss`.
    pub inverted: bool,
}

/// Recompute a bracket's geometry for one side.
pub fn recompute(side: OrderSide, p: &BracketPrices) -> RecomputedGeometry {
    let (risk_per_unit, reward_per_unit) = match side {
        OrderSide::Buy => (p.entry - p.stop_loss, p.take_profit - p.entry),
        OrderSide::Sell => (p.stop_loss - p.entry, p.entry - p.take_profit),
    };
    let inverted = match side {
        OrderSide::Buy => p.take_profit <= p.stop_loss,
        OrderSide::Sell => p.take_profit >= p.stop_loss,
    };
    let risk_reward = if risk_per_unit > Decimal::ZERO {
        reward_per_unit.checked_div(risk_per_unit)
    } else {
        None
    };
    RecomputedGeometry {
        risk_per_unit,
        reward_per_unit,
        risk_reward,
        inverted,
    }
}

/// Worst case at the stop, for the whole position. Signed the same way
/// [`RecomputedGeometry::risk_per_unit`] is.
pub fn max_loss(risk_per_unit: Decimal, qty: Decimal) -> Decimal {
    risk_per_unit * qty
}

/// `qty * reference_price`. Advisory only: the server estimates notional the
/// same way (`risk/validate.rs::size_limits`) but with a richer reference-price
/// precedence that includes the live quote mid, which the browser does not
/// have. A number shown here can therefore differ from the one the server's
/// size caps are applied to, and it is labelled "estimated" in the UI for
/// exactly that reason.
pub fn estimated_notional(qty: Decimal, reference: Decimal) -> Decimal {
    qty * reference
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

    #[test]
    fn max_loss_and_estimated_notional_scale_by_quantity() {
        assert_eq!(max_loss(d("5"), d("10")), d("50"));
        assert_eq!(max_loss(d("0.5"), d("0.001")), d("0.0005"));
        assert_eq!(estimated_notional(d("10"), d("100.26")), d("1002.60"));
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
}
