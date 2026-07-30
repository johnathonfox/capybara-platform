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

/// Relative tolerance for the gap between a target close quantity and what a
/// close order actually submitted, forgiven as fee-shave dust rather than
/// reported as a naked shortfall. See [`partial_close_shortfall`].
fn dust_tolerance() -> Decimal {
    Decimal::new(1, 2) // 0.01 == 1%
}

/// Whether the gap between `target_qty` (the full quantity a caller intended
/// to close) and `submitted_qty` (what the close order actually asked the
/// broker to trade) is material enough to report the position as still
/// unprotected, rather than legitimate fee-shave dust.
///
/// [`closeable_side_qty`]'s LONG clamp (`min(ledger, available)`) can itself
/// produce a small gap when a notional buy's fee shave leaves broker
/// `qty_available` a hair under the ledger qty (LESSONS;
/// `fee_shave_available_below_ledger_sells_available` below pins ~0.3% for a
/// typical case). That gap is the clamp working as designed, not a broker
/// failing to release held shares — Alpaca's cancel is accepted at `204` but
/// settles `pending_cancel` asynchronously, so the release is NOT guaranteed
/// synchronous with the cancel response, and it must not be reported as
/// unprotected. 1% comfortably covers the observed fee-shave magnitude with
/// headroom, while remaining far below what a genuine partial release would
/// plausibly leave unclosed.
///
/// Returns the gap when it is material (`Some`), `None` when there is no gap
/// or the gap is within tolerance. Both inputs are assumed non-negative
/// (callers pass `net_qty.abs()` and a parsed submitted quantity). A short
/// cover is unclamped by [`closeable_side_qty`] (it buys the whole
/// `abs(net_qty)`), so `submitted_qty == target_qty` there and this always
/// returns `None` — no side-awareness needed, the same rule covers both
/// sides.
///
/// Pure: no I/O, no clock.
pub fn partial_close_shortfall(target_qty: Decimal, submitted_qty: Decimal) -> Option<Decimal> {
    if target_qty <= Decimal::ZERO {
        return None;
    }
    let gap = target_qty - submitted_qty;
    if gap <= Decimal::ZERO {
        return None;
    }
    if gap / target_qty > dust_tolerance() {
        Some(gap)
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

    // --- partial_close_shortfall: the panic-sweep shortfall/dust tolerance ---

    #[test]
    fn exact_match_is_no_shortfall() {
        assert_eq!(partial_close_shortfall(d("10"), d("10")), None);
    }

    #[test]
    fn fee_shave_dust_is_not_a_reportable_shortfall() {
        // The same ~0.3% gap fee_shave_available_below_ledger_sells_available
        // pins above -- the clamp working as designed, not a naked position.
        assert_eq!(partial_close_shortfall(d("1.0"), d("0.997")), None);
    }

    #[test]
    fn a_material_shortfall_is_reported_with_the_gap() {
        assert_eq!(partial_close_shortfall(d("10"), d("3")), Some(d("7")));
    }

    #[test]
    fn a_short_cover_is_unclamped_and_so_never_shortfalls() {
        // closeable_side_qty buys the whole abs(net_qty) for a short cover --
        // submitted always equals target, so this is exact-match, unaffected
        // by the dust tolerance.
        let target = d("-3").abs();
        assert_eq!(partial_close_shortfall(target, d("3")), None);
    }

    #[test]
    fn zero_target_is_never_a_shortfall() {
        assert_eq!(partial_close_shortfall(Decimal::ZERO, d("0")), None);
    }

    #[test]
    fn submitted_exceeding_target_is_not_a_shortfall() {
        assert_eq!(partial_close_shortfall(d("5"), d("6")), None);
    }
}
