//! Pure FIFO lot-attribution engine for realized P&L. Realized P&L accrues to
//! whoever OPENED a lot, not whoever closed it — so a broker-generated bracket/
//! OCO close leg (which carries no strategy_id) FIFO-matches the opening lot and
//! the P&L lands on the strategy that opened the position. Money is Decimal.
//! Deterministic: fills are sorted by (ts_ns, order_id) before processing.

use std::collections::BTreeMap;
use std::collections::VecDeque;

use rust_decimal::Decimal;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Buy,
    Sell,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Fill {
    pub ts_ns: i64,
    pub order_id: String,
    pub instrument_id: String,
    pub side: Side,
    pub qty: Decimal,
    pub price: Decimal,
    pub strategy_id: Option<String>,
}

struct Lot {
    remaining: Decimal,
    price: Decimal,
    is_long: bool, // opening buy => long; opening sell => short
    strategy_id: Option<String>,
}

/// Turns filled orders into realized P&L per strategy via per-instrument FIFO
/// lot matching. Realized P&L accrues to whoever OPENED the matched lot.
pub fn realized_pnl_by_strategy(fills: &[Fill]) -> BTreeMap<String, Decimal> {
    let mut sorted: Vec<&Fill> = fills.iter().collect();
    sorted.sort_by(|a, b| a.ts_ns.cmp(&b.ts_ns).then(a.order_id.cmp(&b.order_id)));

    let mut pnl: BTreeMap<String, Decimal> = BTreeMap::new();
    // One FIFO lot queue per instrument.
    let mut books: BTreeMap<String, VecDeque<Lot>> = BTreeMap::new();

    for f in sorted {
        let book = books.entry(f.instrument_id.clone()).or_default();
        let fill_is_long = matches!(f.side, Side::Buy); // buy extends/opens long
        let mut remaining = f.qty;

        // Net open direction of the book: all lots in a book share one direction
        // because a flip fully clears the book before opening the other side.
        let book_is_long = book.front().map(|l| l.is_long);

        let reduces = match book_is_long {
            Some(true) => matches!(f.side, Side::Sell), // long book, a sell reduces
            Some(false) => matches!(f.side, Side::Buy), // short book, a buy reduces
            None => false,                              // empty book: this fill opens
        };

        if reduces {
            while remaining > Decimal::ZERO {
                let Some(front) = book.front_mut() else { break };
                let matched = remaining.min(front.remaining);
                // dir: long lot profits when close > open; short lot profits when close < open.
                let dir = if front.is_long {
                    Decimal::ONE
                } else {
                    Decimal::NEGATIVE_ONE
                };
                let realized = matched * (f.price - front.price) * dir;
                if let Some(sid) = &front.strategy_id {
                    *pnl.entry(sid.clone()).or_insert(Decimal::ZERO) += realized;
                }
                front.remaining -= matched;
                remaining -= matched;
                if front.remaining <= Decimal::ZERO {
                    book.pop_front();
                }
            }
            // Flip through zero: leftover opens a new lot in the fill's direction,
            // tagged with THIS fill's strategy (the flip is a new opening).
            if remaining > Decimal::ZERO {
                book.push_back(Lot {
                    remaining,
                    price: f.price,
                    is_long: fill_is_long,
                    strategy_id: f.strategy_id.clone(),
                });
            }
        } else {
            // Extends or opens: push a lot tagged with the opener's strategy.
            book.push_back(Lot {
                remaining,
                price: f.price,
                is_long: fill_is_long,
                strategy_id: f.strategy_id.clone(),
            });
        }
    }
    pnl
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dec(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn fill(
        ts: i64,
        id: &str,
        inst: &str,
        side: Side,
        qty: &str,
        px: &str,
        strat: Option<&str>,
    ) -> Fill {
        Fill {
            ts_ns: ts,
            order_id: id.into(),
            instrument_id: inst.into(),
            side,
            qty: dec(qty),
            price: dec(px),
            strategy_id: strat.map(|s| s.into()),
        }
    }

    #[test]
    fn long_win_attributes_to_opener() {
        // buy 1@100 (strat a), sell 1@120 (untagged close leg) -> +20 to a
        let fills = vec![
            fill(1, "o1", "BTC-USD.X", Side::Buy, "1", "100", Some("a")),
            fill(2, "o2", "BTC-USD.X", Side::Sell, "1", "120", None),
        ];
        let pnl = realized_pnl_by_strategy(&fills);
        assert_eq!(pnl.get("a"), Some(&dec("20")));
    }

    #[test]
    fn short_win() {
        // sell 1@100 (strat s), buy 1@90 (close) -> +10 to s
        let fills = vec![
            fill(1, "o1", "X", Side::Sell, "1", "100", Some("s")),
            fill(2, "o2", "X", Side::Buy, "1", "90", None),
        ];
        assert_eq!(realized_pnl_by_strategy(&fills).get("s"), Some(&dec("10")));
    }

    #[test]
    fn open_and_close_same_price_is_zero() {
        let fills = vec![
            fill(1, "o1", "X", Side::Buy, "1", "100", Some("a")),
            fill(2, "o2", "X", Side::Sell, "1", "100", None),
        ];
        assert_eq!(realized_pnl_by_strategy(&fills).get("a"), Some(&dec("0")));
    }

    #[test]
    fn partial_close_realizes_matched_only() {
        // buy 3@100, sell 1@110 -> +10; two lots still open (no more realized)
        let fills = vec![
            fill(1, "o1", "X", Side::Buy, "3", "100", Some("a")),
            fill(2, "o2", "X", Side::Sell, "1", "110", None),
        ];
        assert_eq!(realized_pnl_by_strategy(&fills).get("a"), Some(&dec("10")));
    }

    #[test]
    fn fifo_matches_oldest_lot_first() {
        // buy 1@100, buy 1@110, sell 1@130 -> matches the 100 lot -> +30
        let fills = vec![
            fill(1, "o1", "X", Side::Buy, "1", "100", Some("a")),
            fill(2, "o2", "X", Side::Buy, "1", "110", Some("a")),
            fill(3, "o3", "X", Side::Sell, "1", "130", None),
        ];
        assert_eq!(realized_pnl_by_strategy(&fills).get("a"), Some(&dec("30")));
    }

    #[test]
    fn manual_open_is_unattributed() {
        // no strategy on the opener -> no attribution
        let fills = vec![
            fill(1, "o1", "X", Side::Buy, "1", "100", None),
            fill(2, "o2", "X", Side::Sell, "1", "120", None),
        ];
        assert!(realized_pnl_by_strategy(&fills).is_empty());
    }

    #[test]
    fn two_strategies_two_instruments_are_independent() {
        let fills = vec![
            fill(1, "a1", "BTC", Side::Buy, "1", "100", Some("a")),
            fill(2, "a2", "BTC", Side::Sell, "1", "110", None),
            fill(3, "b1", "ETH", Side::Sell, "2", "50", Some("b")),
            fill(4, "b2", "ETH", Side::Buy, "2", "40", None),
        ];
        let pnl = realized_pnl_by_strategy(&fills);
        assert_eq!(pnl.get("a"), Some(&dec("10"))); // long +10
        assert_eq!(pnl.get("b"), Some(&dec("20"))); // short 2*(50-40)=20
    }

    // --- Proptest invariants -------------------------------------------
    //
    // Integer prices/qtys only (bounded ranges) so every Decimal equality
    // assert below is exact — no rounding noise to reason about.

    use proptest::prelude::*;
    use rand::rngs::StdRng;
    use rand::seq::SliceRandom;
    use rand::SeedableRng;

    /// A list of (signed_qty, price) pairs — positive qty is a Buy, negative
    /// is a Sell — that is guaranteed to sum to exactly zero (net position
    /// ends flat). Built by generating a small random bag of nonzero deltas,
    /// then appending one balancing trade in the opposite direction of
    /// whatever the bag's net is (no-op if it already nets to zero).
    fn balanced_signed_deltas() -> impl Strategy<Value = Vec<(i64, i64)>> {
        prop::collection::vec((-50i64..=50, 1i64..=1000), 2..8).prop_filter_map(
            "drop zero deltas; balance the nonzero remainder to net exactly zero",
            |raw| {
                let mut v: Vec<(i64, i64)> = raw.into_iter().filter(|(q, _)| *q != 0).collect();
                if v.is_empty() {
                    return None;
                }
                let total: i64 = v.iter().map(|(q, _)| q).sum();
                if total != 0 {
                    v.push((-total, 500));
                }
                Some(v)
            },
        )
    }

    proptest! {
        // Conservation: for a fully-closed (net position == 0) sequence
        // where every fill — opens AND closes — is tagged to the SAME
        // strategy, the engine's realized P&L must equal the naive signed
        // cash flow, no matter how FIFO internally chose to match lots:
        // every unit bought is eventually sold when the book ends flat, so
        // total realized = total sell notional - total buy notional is a
        // cash-conservation identity independent of match order.
        #[test]
        fn conservation_fully_closed_single_strategy(deltas in balanced_signed_deltas()) {
            let fills: Vec<Fill> = deltas
                .iter()
                .enumerate()
                .map(|(i, (qty, price))| Fill {
                    ts_ns: i as i64,
                    order_id: format!("o{i}"),
                    instrument_id: "X".into(),
                    side: if *qty > 0 { Side::Buy } else { Side::Sell },
                    qty: Decimal::from(qty.abs()),
                    price: Decimal::from(*price),
                    strategy_id: Some("s".into()),
                })
                .collect();

            let naive: Decimal = fills.iter().fold(Decimal::ZERO, |acc, f| {
                let notional = f.qty * f.price;
                match f.side {
                    Side::Sell => acc + notional,
                    Side::Buy => acc - notional,
                }
            });

            let pnl = realized_pnl_by_strategy(&fills);
            prop_assert_eq!(pnl.get("s"), Some(&naive));
        }
    }

    proptest! {
        // Sign: a single long round trip realizes exactly qty*(p2-p1).
        #[test]
        fn sign_long_round_trip(qty in 1i64..=1000, p1 in 1i64..=1000, p2 in 1i64..=1000) {
            let fills = vec![
                fill(1, "o1", "X", Side::Buy, &qty.to_string(), &p1.to_string(), Some("s")),
                fill(2, "o2", "X", Side::Sell, &qty.to_string(), &p2.to_string(), None),
            ];
            let expected = Decimal::from(qty) * (Decimal::from(p2) - Decimal::from(p1));
            let pnl = realized_pnl_by_strategy(&fills);
            prop_assert_eq!(pnl.get("s"), Some(&expected));
        }
    }

    proptest! {
        // Sign: a single short round trip realizes exactly qty*(p1-p2).
        #[test]
        fn sign_short_round_trip(qty in 1i64..=1000, p1 in 1i64..=1000, p2 in 1i64..=1000) {
            let fills = vec![
                fill(1, "o1", "X", Side::Sell, &qty.to_string(), &p1.to_string(), Some("s")),
                fill(2, "o2", "X", Side::Buy, &qty.to_string(), &p2.to_string(), None),
            ];
            let expected = Decimal::from(qty) * (Decimal::from(p1) - Decimal::from(p2));
            let pnl = realized_pnl_by_strategy(&fills);
            prop_assert_eq!(pnl.get("s"), Some(&expected));
        }
    }

    /// A batch of fills across a few instruments/strategies, each with a
    /// distinct `ts_ns` (its index) so the (ts_ns, order_id) sort is
    /// order-independent regardless of the order the Vec is handed in.
    fn arbitrary_fills() -> impl Strategy<Value = Vec<Fill>> {
        prop::collection::vec(
            (
                prop_oneof![Just(Side::Buy), Just(Side::Sell)],
                1i64..=1000,
                1i64..=1000,
                prop_oneof![Just("BTC"), Just("ETH"), Just("SOL")],
                prop_oneof![Just(None::<&str>), Just(Some("a")), Just(Some("b"))],
            ),
            2..12,
        )
        .prop_map(|rows| {
            rows.into_iter()
                .enumerate()
                .map(|(i, (side, qty, price, inst, strat))| Fill {
                    ts_ns: i as i64,
                    order_id: format!("o{i}"),
                    instrument_id: inst.to_string(),
                    side,
                    qty: Decimal::from(qty),
                    price: Decimal::from(price),
                    strategy_id: strat.map(|s| s.to_string()),
                })
                .collect()
        })
    }

    proptest! {
        // Determinism: shuffling the input Vec's order (ts_ns stay attached
        // to their original fill, so values are unchanged, only the Vec's
        // element order is scrambled) must not change the output map.
        #[test]
        fn shuffled_input_order_is_deterministic(fills in arbitrary_fills(), seed in any::<u64>()) {
            let pnl_original = realized_pnl_by_strategy(&fills);

            let mut shuffled = fills.clone();
            let mut rng = StdRng::seed_from_u64(seed);
            shuffled.shuffle(&mut rng);

            let pnl_shuffled = realized_pnl_by_strategy(&shuffled);
            prop_assert_eq!(pnl_original, pnl_shuffled);
        }
    }
}
