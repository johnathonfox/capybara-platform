//! Pure protective-close sizing. A notional (fee-shaved) buy can leave broker
//! `qty_available` below our ledger qty, so a long sells `min(ledger,
//! available)` — never more than the broker says is sellable (LESSONS). A
//! short covers with a buy of the full short size — a cover is never
//! fee-shaved and is never shortability-gated (that gate only blocks sells),
//! so it is intentionally unclamped by `qty_available`. No I/O.

use rust_decimal::Decimal;

/// The quantity to submit on a LONG protective close: `min(ledger,
/// available)`, clamped at zero (nothing closeable if either is
/// non-positive). Kept as a standalone helper for the long/sell fee-shave
/// case; `closeable_side_qty` is the side-aware entry point close/flatten
/// callers should use.
pub fn closeable_qty(ledger_qty: Decimal, qty_available: Decimal) -> Decimal {
    let m = ledger_qty.min(qty_available);
    if m > Decimal::ZERO {
        m
    } else {
        Decimal::ZERO
    }
}

/// Side-aware close sizing from a signed net-position ledger:
/// - LONG (`ledger_qty > 0`): `("sell", min(ledger, qty_available))` — the
///   existing fee-shave clamp; the result always keeps net position ≥ 0, so
///   it can never trip the shortability gate (Task 4), which only blocks a
///   sell that would take net position below zero.
/// - SHORT (`ledger_qty < 0`): `("buy", abs(ledger_qty))` — cover the whole
///   short. Unclamped by `qty_available` (that's a sell/fee-shave concept); a
///   buy is never shortability-gated. Buying power is the broker's concern.
/// - FLAT (`ledger_qty == 0`): `None`, nothing closeable.
pub fn closeable_side_qty(
    ledger_qty: Decimal,
    qty_available: Decimal,
) -> Option<(&'static str, Decimal)> {
    if ledger_qty > Decimal::ZERO {
        let qty = closeable_qty(ledger_qty, qty_available);
        if qty > Decimal::ZERO {
            Some(("sell", qty))
        } else {
            None
        }
    } else if ledger_qty < Decimal::ZERO {
        Some(("buy", ledger_qty.abs()))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;
    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    #[test]
    fn fee_shave_available_below_ledger_sells_available() {
        assert_eq!(closeable_qty(d("1.0"), d("0.997")), d("0.997"));
    }
    #[test]
    fn ledger_below_available_sells_ledger() {
        assert_eq!(closeable_qty(d("2"), d("5")), d("2"));
    }
    #[test]
    fn zero_available_is_nothing_closeable() {
        assert_eq!(closeable_qty(d("2"), d("0")), Decimal::ZERO);
    }
    #[test]
    fn negative_ledger_is_nothing_closeable() {
        assert_eq!(closeable_qty(d("-1"), d("5")), Decimal::ZERO);
    }

    // --- closeable_side_qty: side-aware close/flatten sizing ---

    #[test]
    fn long_ledger_sells_min_of_ledger_and_available() {
        assert_eq!(closeable_side_qty(d("2"), d("5")), Some(("sell", d("2"))));
    }

    #[test]
    fn long_ledger_fee_shaved_below_available_sells_available() {
        assert_eq!(
            closeable_side_qty(d("1.0"), d("0.997")),
            Some(("sell", d("0.997")))
        );
    }

    #[test]
    fn short_ledger_covers_with_buy_of_abs_ledger_unclamped_by_available() {
        // Cover buys the whole short regardless of qty_available — qty_available
        // is a sell/fee-shave concept, not a buy-to-cover one.
        assert_eq!(closeable_side_qty(d("-3"), d("0")), Some(("buy", d("3"))));
        assert_eq!(closeable_side_qty(d("-3"), d("1")), Some(("buy", d("3"))));
    }

    #[test]
    fn flat_ledger_is_nothing_closeable() {
        assert_eq!(closeable_side_qty(Decimal::ZERO, d("5")), None);
    }

    #[test]
    fn long_ledger_zero_available_is_nothing_closeable() {
        assert_eq!(closeable_side_qty(d("2"), Decimal::ZERO), None);
    }

    #[test]
    fn long_close_never_exceeds_the_ledger_boundary() {
        // A long close must never sell more than the ledger — over-selling
        // would open a short and trip the shortability gate (Task 4's
        // cross-task invariant).
        for (ledger, avail) in [
            (d("1"), d("100")),
            (d("0.5"), d("0.5")),
            (d("10"), d("9.999")),
        ] {
            if let Some((side, qty)) = closeable_side_qty(ledger, avail) {
                assert_eq!(side, "sell");
                assert!(qty <= ledger, "sell qty {qty} exceeded ledger {ledger}");
            }
        }
    }
}
