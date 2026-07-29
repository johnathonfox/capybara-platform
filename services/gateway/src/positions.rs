//! Pure position netting. Net qty per instrument = Σ signed latest cumulative
//! `filled_qty` (buy +, sell −). The consumer maintains the running net by
//! applying the delta between an order's prior and current cumulative fill.
//!
//! The arithmetic takes a typed [`OrderSide`], which has no unknown variant.
//! That is the point: this module used to string-match `"buy"`/`"sell"` and
//! map everything else to `Decimal::ZERO`, so an order whose side the gateway
//! did not recognize contributed nothing to the net position and did so
//! silently (spec finding I7). Making the wire parse fallible and explicit —
//! [`position_after`] returns `Option` — moves that decision to a caller that
//! can log and meter it instead of writing a wrong number.

use std::str::FromStr;

use contracts::ws::OrderSide;
use rust_decimal::Decimal;

/// Signed contribution of one order's cumulative filled qty.
///
/// An unparseable qty contributes zero (degrade, never panic) — that is a
/// genuinely-absent number. An unknown *side* cannot reach this function at
/// all; see the module doc.
pub fn signed_filled(side: OrderSide, filled_qty: &str) -> Decimal {
    let q = Decimal::from_str(filled_qty).unwrap_or(Decimal::ZERO);
    match side {
        OrderSide::Buy => q,
        OrderSide::Sell => -q,
    }
}

/// New net position after an order event: remove the order's prior signed
/// contribution (if we'd seen it before) and add its new one.
pub fn apply_delta(
    old_position: Decimal,
    prior: Option<(OrderSide, &str)>,
    new_side: OrderSide,
    new_filled_qty: &str,
) -> Decimal {
    let removed = prior
        .map(|(s, q)| signed_filled(s, q))
        .unwrap_or(Decimal::ZERO);
    old_position - removed + signed_filled(new_side, new_filled_qty)
}

/// Outcome of reading the stored base position from the LVC, collapsed to
/// the three states the position math actually cares about. A caller builds
/// this from the raw `redis::RedisResult<Option<String>>` at the boundary
/// (see `ingest::run_orders`); keeping the states apart here is what makes
/// "the read failed" and "nothing is stored yet" impossible to conflate on
/// the way into [`resolve_old_position`].
pub enum PositionRead<'a> {
    /// The read itself failed (connection error, timeout, ...).
    ReadFailed,
    /// No value stored yet for this instrument — a legitimate zero base.
    Absent,
    /// A value was read; whether it parses as a decimal is still open.
    Stored(&'a str),
}

/// Resolve the base position a new net should be computed from.
///
/// `None` means the base is unknowable and the caller must refuse to
/// compute or write anything — the same refusal [`position_after`] already
/// makes for an unrecognized side, on the other operand of the same sum. A
/// Redis read failure or a corrupt (unparseable) stored value are both
/// refused this way; only a genuinely-absent key resolves to
/// `Decimal::ZERO`, because that is the one case that legitimately means
/// "no position yet," not "we don't know."
pub fn resolve_old_position(read: PositionRead<'_>) -> Option<Decimal> {
    match read {
        PositionRead::ReadFailed => None,
        PositionRead::Absent => Some(Decimal::ZERO),
        PositionRead::Stored(s) => Decimal::from_str(s).ok(),
    }
}

/// The wire-string boundary: net position after an order event whose sides
/// arrive as the wire spellings stored in the LVC.
///
/// `None` means at least one side is not a value this build understands, so
/// **no position update can be computed**. That is not the same as zero: the
/// caller must leave the stored net alone and surface the fact, because
/// silently treating an unrecognized side as a zero contribution is exactly
/// the bug this replaces (spec finding I7). An unknown *prior* side is
/// refused for the same reason — a contribution we could not sign is one we
/// cannot remove.
pub fn position_after(
    old_position: Decimal,
    prior: Option<(&str, &str)>,
    new_side_wire: &str,
    new_filled_qty: &str,
) -> Option<Decimal> {
    let new_side = OrderSide::from_wire(new_side_wire)?;
    let prior_typed = match prior {
        None => None,
        Some((s, q)) => Some((OrderSide::from_wire(s)?, q)),
    };
    Some(apply_delta(
        old_position,
        prior_typed,
        new_side,
        new_filled_qty,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn signed_by_side() {
        assert_eq!(signed_filled(OrderSide::Buy, "3"), dec!(3));
        assert_eq!(signed_filled(OrderSide::Sell, "3"), dec!(-3));
        // An unparseable qty still degrades to zero rather than panicking —
        // unlike an unknown SIDE, a missing number genuinely means "no fill".
        assert_eq!(signed_filled(OrderSide::Buy, ""), dec!(0));
        assert_eq!(signed_filled(OrderSide::Buy, "not-a-number"), dec!(0));
    }

    #[test]
    fn apply_delta_first_fill_and_increment() {
        // First time we see this order: no prior contribution.
        let p = apply_delta(dec!(0), None, OrderSide::Buy, "10");
        assert_eq!(p, dec!(10));
        // Same order goes 10 -> 15 filled: net moves by +5, not +15.
        let p = apply_delta(p, Some((OrderSide::Buy, "10")), OrderSide::Buy, "15");
        assert_eq!(p, dec!(15));
    }

    #[test]
    fn apply_delta_is_idempotent_on_replay() {
        let p = apply_delta(dec!(10), Some((OrderSide::Buy, "10")), OrderSide::Buy, "10");
        assert_eq!(p, dec!(10));
    }

    #[test]
    fn sell_reduces() {
        let p = apply_delta(dec!(10), None, OrderSide::Sell, "4");
        assert_eq!(p, dec!(6));
    }

    #[test]
    fn position_after_nets_a_known_side() {
        assert_eq!(position_after(dec!(0), None, "buy", "10"), Some(dec!(10)));
        assert_eq!(
            position_after(dec!(10), Some(("buy", "10")), "buy", "15"),
            Some(dec!(15))
        );
        assert_eq!(position_after(dec!(10), None, "sell", "4"), Some(dec!(6)));
    }

    #[test]
    fn an_unknown_side_yields_no_update_rather_than_a_silent_zero() {
        // Finding I7, the half the spec's single-change description misses.
        // Before: unknown proto side -> "" -> the `_` arm -> Decimal::ZERO,
        // so a real fill silently never moved the net position and the
        // operator's position number was quietly wrong. Fixing only the
        // enum->string fallback would have produced "99" here, which still
        // is not "buy"/"sell" and still would have hit that arm.
        //
        // `None` is not "zero": the caller must decide what to do, and
        // `ingest::run_orders` logs + meters + leaves the stored net alone.
        assert_eq!(position_after(dec!(10), None, "99", "5"), None);
        assert_eq!(position_after(dec!(10), None, "", "5"), None);
        assert_eq!(position_after(dec!(10), None, "unspecified", "5"), None);

        // Proof the old behavior is really gone: a known side of the same
        // shape does move the net, so `None` above is a refusal, not a no-op
        // that happens to look the same.
        assert_eq!(position_after(dec!(10), None, "buy", "5"), Some(dec!(15)));
    }

    #[test]
    fn a_failed_read_refuses_rather_than_defaulting_to_zero() {
        // The bug this closes: a transient Redis error used to collapse to
        // `None` indistinguishably from "nothing stored," which meant
        // `old_pos` silently became `Decimal::ZERO` and the caller wrote a
        // new net computed from an empty base over a correct stored value.
        // `ReadFailed` must resolve to `None` (refuse), never `Some(ZERO)`.
        assert_eq!(resolve_old_position(PositionRead::ReadFailed), None);
    }

    #[test]
    fn an_absent_key_is_still_a_legitimate_zero_base() {
        // A genuinely-first-ever position must keep working: absent is not
        // the same fact as failed, and must not start refusing.
        assert_eq!(resolve_old_position(PositionRead::Absent), Some(dec!(0)));
    }

    #[test]
    fn an_unparseable_stored_value_is_refused_like_a_failed_read() {
        // Corrupt cache contents are refused the same way as a read error —
        // not treated as an absent key, which would silently zero the base.
        assert_eq!(
            resolve_old_position(PositionRead::Stored("not-a-number")),
            None
        );
        assert_eq!(resolve_old_position(PositionRead::Stored("")), None);
    }

    #[test]
    fn a_stored_value_that_parses_resolves_to_that_decimal() {
        assert_eq!(
            resolve_old_position(PositionRead::Stored("42.5")),
            Some(dec!(42.5))
        );
    }

    #[test]
    fn an_unknown_prior_side_is_equally_refused() {
        // We cannot remove a contribution we were never able to sign, so
        // guessing here would corrupt the net in the opposite direction.
        assert_eq!(
            position_after(dec!(10), Some(("99", "5")), "buy", "7"),
            None
        );
        assert_eq!(position_after(dec!(10), Some(("", "5")), "buy", "7"), None);
    }
}
