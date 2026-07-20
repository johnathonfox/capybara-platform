//! Pure position netting. Net qty per instrument = Σ signed latest cumulative
//! `filled_qty` (buy +, sell −). The consumer maintains the running net by
//! applying the delta between an order's prior and current cumulative fill.

use std::str::FromStr;

use rust_decimal::Decimal;

/// Signed contribution of one order's cumulative filled qty. Unknown side or
/// unparseable qty contributes zero (degrade, never panic).
pub fn signed_filled(side: &str, filled_qty: &str) -> Decimal {
    let q = Decimal::from_str(filled_qty).unwrap_or(Decimal::ZERO);
    match side {
        "buy" => q,
        "sell" => -q,
        _ => Decimal::ZERO,
    }
}

/// New net position after an order event: remove the order's prior signed
/// contribution (if we'd seen it before) and add its new one.
pub fn apply_delta(
    old_position: Decimal,
    prior: Option<(&str, &str)>,
    new_side: &str,
    new_filled_qty: &str,
) -> Decimal {
    let removed = prior
        .map(|(s, q)| signed_filled(s, q))
        .unwrap_or(Decimal::ZERO);
    old_position - removed + signed_filled(new_side, new_filled_qty)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn signed_by_side() {
        assert_eq!(signed_filled("buy", "3"), dec!(3));
        assert_eq!(signed_filled("sell", "3"), dec!(-3));
        assert_eq!(signed_filled("", "3"), dec!(0));
        assert_eq!(signed_filled("buy", ""), dec!(0));
    }

    #[test]
    fn apply_delta_first_fill_and_increment() {
        // First time we see this order: no prior contribution.
        let p = apply_delta(dec!(0), None, "buy", "10");
        assert_eq!(p, dec!(10));
        // Same order goes 10 → 15 filled: net moves by +5, not +15.
        let p = apply_delta(p, Some(("buy", "10")), "buy", "15");
        assert_eq!(p, dec!(15));
    }

    #[test]
    fn apply_delta_is_idempotent_on_replay() {
        let p = apply_delta(dec!(10), Some(("buy", "10")), "buy", "10");
        assert_eq!(p, dec!(10));
    }

    #[test]
    fn sell_reduces() {
        let p = apply_delta(dec!(10), None, "sell", "4");
        assert_eq!(p, dec!(6));
    }
}
