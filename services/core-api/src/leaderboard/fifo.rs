//! Pure FIFO lot-attribution engine for realized P&L. Realized P&L accrues to
//! whoever OPENED a lot, not whoever closed it — so a broker-generated bracket/
//! OCO close leg (which carries no strategy) FIFO-matches the opening lot and
//! the P&L lands on the strategy that opened the position. Money is Decimal.
//! Deterministic: fills are sorted by (ts_ns, source) before processing.
//!
//! The attribution key is `(strategy_id, version)` (R-BL5), not the id alone: a
//! version handover is normally between two versions of the SAME strategy, and
//! dividing them is the handover's whole job. The leaderboard still shows one
//! row per strategy — `realized_pnl_by_id` sums across versions, and a proptest
//! pins that this sum cannot move because versions were introduced.

use std::collections::BTreeMap;
use std::collections::VecDeque;

use rust_decimal::Decimal;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Buy,
    Sell,
}

/// The attribution key. `version: None` means "attributed to a strategy,
/// version unrecorded" — a legitimate, distinct bucket for every row predating
/// R-BL5 and for every file-mode bot boot. It is NEVER folded into version 1.
/// `Ord` is derived so the output map is deterministic; `None` sorts before
/// every `Some`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct StrategyKey {
    pub id: String,
    pub version: Option<i32>,
}

impl StrategyKey {
    /// The unversioned bucket for `id` — what every pre-R-BL5 fill and every
    /// file-mode bot order keys to.
    pub fn unversioned(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            version: None,
        }
    }
}

/// Where a fill came from. A `Handover` fill is SYNTHETIC: it moved no money
/// and touched no broker, so it must never be counted anywhere that counts
/// trades. Modelled as a sum type rather than a bool beside an `order_id` so a
/// synthetic fill cannot carry a real order id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FillSource {
    Order(String),
    Handover(i64),
    /// An in-kind broker fee, from `position_adjustments` (B5-BL9). Carries the
    /// Alpaca activity id.
    ///
    /// **Not synthetic.** Alpaca takes its crypto taker fee in the coin itself,
    /// so this fill moved real money and the broker really took it — the exact
    /// opposite of `Handover`, which is a paper entry that moved nothing.
    FeeInKind(String),
    /// One leg of a stock split, from `position_adjustments` (F-43). Carries
    /// the Alpaca activity id. A `Sell` leg is the broker's old shares
    /// removed, a `Buy` leg its new shares added. Not a trade: [`walk`]
    /// applies a split's legs together, rescaling the open lots, and realizes
    /// nothing.
    Split(String),
}

impl FillSource {
    /// Deterministic tiebreaker within one `ts_ns`. Zero-padded so handovers
    /// order among themselves numerically rather than lexicographically —
    /// determinism is the requirement here, not a claim that either ordering
    /// against a real order at the same nanosecond is economically preferable.
    pub fn sort_key(&self) -> String {
        match self {
            FillSource::Order(id) => id.clone(),
            FillSource::Handover(h) => format!("handover:{h:020}"),
            FillSource::FeeInKind(id) => format!("feeinkind:{id}"),
            FillSource::Split(id) => format!("split:{id}"),
        }
    }

    /// Whether this fill moved no money and touched no broker. Nothing counts
    /// trades from fills today (`num_trades` comes from the backtest report);
    /// this exists so that anything which starts to must exclude synthetics.
    ///
    /// `Handover` only. A `Split` is not synthetic either: it moved no money,
    /// but the broker's shares really changed, and dropping it from the walk
    /// would leave the lots at their old size and price.
    ///
    /// **`FeeInKind` is deliberately NOT synthetic** — the
    /// broker really took that quantity, in the coin, and it is a real cost.
    /// Sweeping it in here because it is "not a real order" would silently
    /// exclude ~0.25% per crypto side from anything that later counts trades,
    /// which is the class of defect B5-BL9 exists to close.
    pub fn is_synthetic(&self) -> bool {
        matches!(self, FillSource::Handover(_))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Fill {
    pub ts_ns: i64,
    pub source: FillSource,
    pub instrument_id: String,
    pub side: Side,
    pub qty: Decimal,
    pub price: Decimal,
    pub strategy: Option<StrategyKey>,
}

struct Lot {
    remaining: Decimal,
    price: Decimal,
    is_long: bool, // opening buy => long; opening sell => short
    strategy: Option<StrategyKey>,
}

/// One closed match: P&L, the instrument it happened on, and the key it is
/// owed to. Emitted by [`walk`] so that "per strategy" and "per instrument" are
/// two folds over ONE lot-matching implementation rather than two
/// implementations that must be kept agreeing.
#[derive(Debug, Clone, PartialEq)]
struct Realized {
    instrument_id: String,
    /// The OPENER's key. `None` when the opening lot carried no strategy.
    strategy: Option<StrategyKey>,
    amount: Decimal,
}

/// The FIFO lot walk. Per-instrument books; realized P&L accrues to whoever
/// OPENED the matched lot.
fn walk(fills: &[Fill]) -> Vec<Realized> {
    // F-43: each split's legs summed per instrument and posting time, as
    // (shares removed, shares added), so the split is applied once, whichever
    // leg sorts first.
    let mut splits: BTreeMap<(String, i64), (Decimal, Decimal)> = BTreeMap::new();
    for f in fills {
        if let FillSource::Split(_) = f.source {
            let legs = splits
                .entry((f.instrument_id.clone(), f.ts_ns))
                .or_default();
            match f.side {
                Side::Sell => legs.0 += f.qty,
                Side::Buy => legs.1 += f.qty,
            }
        }
    }

    let mut sorted: Vec<&Fill> = fills.iter().collect();
    sorted.sort_by(|a, b| {
        a.ts_ns
            .cmp(&b.ts_ns)
            .then_with(|| a.source.sort_key().cmp(&b.source.sort_key()))
    });

    let mut out: Vec<Realized> = Vec::new();
    // One FIFO lot queue per instrument.
    let mut books: BTreeMap<String, VecDeque<Lot>> = BTreeMap::new();

    for f in sorted {
        let book = books.entry(f.instrument_id.clone()).or_default();
        if let FillSource::Split(_) = f.source {
            if let Some((removed, added)) = splits.remove(&(f.instrument_id.clone(), f.ts_ns)) {
                split_lots(book, removed, added);
            }
            continue;
        }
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
                out.push(Realized {
                    instrument_id: f.instrument_id.clone(),
                    strategy: front.strategy.clone(),
                    amount: matched * (f.price - front.price) * dir,
                });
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
                    strategy: f.strategy.clone(),
                });
            }
        } else {
            // Extends or opens: push a lot tagged with the opener's strategy.
            book.push_back(Lot {
                remaining,
                price: f.price,
                is_long: fill_is_long,
                strategy: f.strategy.clone(),
            });
        }
    }
    out
}

/// Apply a split to one instrument's open lots: `removed` old shares became
/// `added` new ones. Each lot's size scales by `added / removed` and its price
/// by the inverse, so every lot keeps its cost and its owner, and nothing is
/// realized (F-43). A split missing a leg changes nothing here; the ledger's
/// quantity is the divergence check's to report.
fn split_lots(book: &mut VecDeque<Lot>, removed: Decimal, added: Decimal) {
    if removed <= Decimal::ZERO || added <= Decimal::ZERO {
        return;
    }
    let ratio = added / removed;
    for lot in book.iter_mut() {
        lot.remaining *= ratio;
        lot.price /= ratio;
    }
}

/// Turns filled orders into realized P&L per attribution key via per-instrument
/// FIFO lot matching. Realized P&L accrues to whoever OPENED the matched lot.
pub fn realized_pnl_by_strategy(fills: &[Fill]) -> BTreeMap<StrategyKey, Decimal> {
    let mut pnl: BTreeMap<StrategyKey, Decimal> = BTreeMap::new();
    for r in walk(fills) {
        if let Some(key) = r.strategy {
            *pnl.entry(key).or_insert(Decimal::ZERO) += r.amount;
        }
    }
    pnl
}

/// Realized P&L per INSTRUMENT, account-wide — the "from what" behind the
/// account panel's period figure (F-14). One row per instrument, including
/// P&L from lots no strategy ever owned (manual orders, and the externally
/// placed orders migration `0015` classifies `origin = 3` and deliberately
/// keeps, because they moved this account).
///
/// # Synthetic fills are excluded, and that is the whole subtlety
///
/// A version handover is a transfer PAIR at the mark: one fill consuming the
/// old version's lots, one opening equivalent lots for the new one. For
/// per-strategy P&L that pair is load-bearing — dividing the two versions is
/// the handover's entire job. Account-wide it is a paper entry: the broker
/// position never closed, nothing was sold, and counting it would report
/// realized P&L on an account that flattened nothing.
///
/// Dropping the pair is EQUIVALENT, not lossy. Consume-X-at-mark followed by
/// open-X-at-mark leaves the same quantity in the book; removing both leaves
/// the original lot at its original price, so the P&L realizes when the
/// position actually closes at the broker, which is when it became real.
/// `FillSource::is_synthetic` exists for exactly this and says so.
pub fn realized_pnl_by_instrument(fills: &[Fill]) -> BTreeMap<String, Decimal> {
    let real: Vec<Fill> = fills
        .iter()
        .filter(|f| !f.source.is_synthetic())
        .cloned()
        .collect();

    let mut pnl: BTreeMap<String, Decimal> = BTreeMap::new();
    for r in walk(&real) {
        *pnl.entry(r.instrument_id).or_insert(Decimal::ZERO) += r.amount;
    }
    pnl
}

/// Per-STRATEGY totals, summed across versions. This is what the leaderboard
/// shows: one row per strategy, not per version. The finer per-version key
/// exists for R-BL5's handover and for the strategy page's per-version view
/// ([`realized_pnl_versions_of`]).
pub fn realized_pnl_by_id(fills: &[Fill]) -> BTreeMap<String, Decimal> {
    let mut out: BTreeMap<String, Decimal> = BTreeMap::new();
    for (key, pnl) in realized_pnl_by_strategy(fills) {
        *out.entry(key.id).or_insert(Decimal::ZERO) += pnl;
    }
    out
}

/// One strategy's realized P&L per version (gap #34): newest version first,
/// the unrecorded bucket (`None`) last.
///
/// The same buckets [`realized_pnl_by_id`] sums, so the rows always add up to
/// the leaderboard's figure. `None` stays its own row and is never folded into
/// version 1, for the reason [`StrategyKey`] gives. A version with no closed
/// lot has no row at all, which is different from a row that closed at zero.
pub fn realized_pnl_versions_of(fills: &[Fill], id: &str) -> Vec<(Option<i32>, Decimal)> {
    let mut out: Vec<(Option<i32>, Decimal)> = realized_pnl_by_strategy(fills)
        .into_iter()
        .filter(|(key, _)| key.id == id)
        .map(|(key, pnl)| (key.version, pnl))
        .collect();
    out.sort_by(|a, b| match (a.0, b.0) {
        (Some(x), Some(y)) => y.cmp(&x),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dec(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    /// Builds an UNVERSIONED-key fill — the shape every pre-R-BL5 test means,
    /// and the shape every existing row in the database has.
    fn fill(
        ts: i64,
        id: &str,
        inst: &str,
        side: Side,
        qty: &str,
        px: &str,
        strat: Option<&str>,
    ) -> Fill {
        keyed_fill(
            ts,
            id,
            inst,
            side,
            qty,
            px,
            strat.map(StrategyKey::unversioned),
        )
    }

    fn keyed_fill(
        ts: i64,
        id: &str,
        inst: &str,
        side: Side,
        qty: &str,
        px: &str,
        strategy: Option<StrategyKey>,
    ) -> Fill {
        Fill {
            ts_ns: ts,
            source: FillSource::Order(id.into()),
            instrument_id: inst.into(),
            side,
            qty: dec(qty),
            price: dec(px),
            strategy,
        }
    }

    #[test]
    fn long_win_attributes_to_opener() {
        // buy 1@100 (strat a), sell 1@120 (untagged close leg) -> +20 to a
        let fills = vec![
            fill(1, "o1", "BTC-USD.X", Side::Buy, "1", "100", Some("a")),
            fill(2, "o2", "BTC-USD.X", Side::Sell, "1", "120", None),
        ];
        let pnl = realized_pnl_by_id(&fills);
        assert_eq!(pnl.get("a"), Some(&dec("20")));
    }

    #[test]
    fn short_win() {
        // sell 1@100 (strat s), buy 1@90 (close) -> +10 to s
        let fills = vec![
            fill(1, "o1", "X", Side::Sell, "1", "100", Some("s")),
            fill(2, "o2", "X", Side::Buy, "1", "90", None),
        ];
        assert_eq!(realized_pnl_by_id(&fills).get("s"), Some(&dec("10")));
    }

    #[test]
    fn open_and_close_same_price_is_zero() {
        let fills = vec![
            fill(1, "o1", "X", Side::Buy, "1", "100", Some("a")),
            fill(2, "o2", "X", Side::Sell, "1", "100", None),
        ];
        assert_eq!(realized_pnl_by_id(&fills).get("a"), Some(&dec("0")));
    }

    #[test]
    fn partial_close_realizes_matched_only() {
        // buy 3@100, sell 1@110 -> +10; two lots still open (no more realized)
        let fills = vec![
            fill(1, "o1", "X", Side::Buy, "3", "100", Some("a")),
            fill(2, "o2", "X", Side::Sell, "1", "110", None),
        ];
        assert_eq!(realized_pnl_by_id(&fills).get("a"), Some(&dec("10")));
    }

    #[test]
    fn fifo_matches_oldest_lot_first() {
        // buy 1@100, buy 1@110, sell 1@130 -> matches the 100 lot -> +30
        let fills = vec![
            fill(1, "o1", "X", Side::Buy, "1", "100", Some("a")),
            fill(2, "o2", "X", Side::Buy, "1", "110", Some("a")),
            fill(3, "o3", "X", Side::Sell, "1", "130", None),
        ];
        assert_eq!(realized_pnl_by_id(&fills).get("a"), Some(&dec("30")));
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
        let pnl = realized_pnl_by_id(&fills);
        assert_eq!(pnl.get("a"), Some(&dec("10"))); // long +10
        assert_eq!(pnl.get("b"), Some(&dec("20"))); // short 2*(50-40)=20
    }

    // --- The versioned key (R-BL5) --------------------------------------

    /// Two versions of ONE strategy on one instrument are two buckets, and
    /// their sum is the single-bucket total. This is precisely the split a
    /// handover exists to make, and it is not expressible on `id` alone.
    #[test]
    fn two_versions_of_one_strategy_are_distinct_buckets_that_sum_to_the_whole() {
        let v2 = StrategyKey {
            id: "r".into(),
            version: Some(2),
        };
        let v3 = StrategyKey {
            id: "r".into(),
            version: Some(3),
        };
        let fills = vec![
            keyed_fill(1, "o1", "X", Side::Buy, "1", "100", Some(v2.clone())),
            keyed_fill(2, "o2", "X", Side::Buy, "1", "200", Some(v3.clone())),
            keyed_fill(3, "o3", "X", Side::Sell, "2", "250", None),
        ];
        let pnl = realized_pnl_by_strategy(&fills);
        assert_eq!(pnl.get(&v2), Some(&dec("150")));
        assert_eq!(pnl.get(&v3), Some(&dec("50")));
        assert_eq!(realized_pnl_by_id(&fills).get("r"), Some(&dec("200")));
    }

    /// `(id, NULL)` is its own bucket, NEVER folded into version 1. Every row
    /// that predates R-BL5 lands here, as does every file-mode bot order.
    #[test]
    fn an_unversioned_key_is_not_version_one() {
        let unversioned = StrategyKey::unversioned("r");
        let v1 = StrategyKey {
            id: "r".into(),
            version: Some(1),
        };
        let fills = vec![
            keyed_fill(
                1,
                "o1",
                "X",
                Side::Buy,
                "1",
                "100",
                Some(unversioned.clone()),
            ),
            keyed_fill(2, "o2", "X", Side::Sell, "1", "110", None),
        ];
        let pnl = realized_pnl_by_strategy(&fills);
        assert_eq!(pnl.get(&unversioned), Some(&dec("10")));
        assert_eq!(pnl.get(&v1), None);
    }

    /// A synthetic handover fill is distinguishable from a real order fill.
    /// Nothing counts trades from fills today; if anything ever does, it must
    /// be able to exclude these, because they moved no money.
    #[test]
    fn a_handover_source_is_synthetic_and_an_order_source_is_not() {
        assert!(FillSource::Handover(1).is_synthetic());
        assert!(!FillSource::Order("capy-1".into()).is_synthetic());
    }

    /// The in-kind crypto fee is a REAL cost, not a paper entry. Pricing the
    /// correction at ZERO means closing the dust realizes a loss equal to its
    /// cost basis — and FIFO's "P&L accrues to whoever OPENED the lot" rule
    /// then lands it on the opening strategy with no special case.
    ///
    /// The round trip itself is at a flat price, so the ONLY P&L here is the
    /// fee: 0.0000005 * 64000 = 0.032.
    #[test]
    fn an_in_kind_fee_realizes_a_cost_against_the_opener() {
        let k = StrategyKey {
            id: "btc-reversion-v1".into(),
            version: Some(1),
        };
        let fills = vec![
            keyed_fill(
                1,
                "o-buy",
                "BTC-USD.X",
                Side::Buy,
                "0.0002",
                "64000",
                Some(k.clone()),
            ),
            keyed_fill(
                2,
                "o-sell",
                "BTC-USD.X",
                Side::Sell,
                "0.0001995",
                "64000",
                Some(k.clone()),
            ),
            Fill {
                ts_ns: 3,
                source: FillSource::FeeInKind("cfee-1".into()),
                instrument_id: "BTC-USD.X".into(),
                side: Side::Sell,
                qty: dec("0.0000005"),
                price: Decimal::ZERO,
                strategy: Some(k.clone()),
            },
        ];
        assert_eq!(
            realized_pnl_by_strategy(&fills).get(&k),
            Some(&dec("-0.032"))
        );
    }

    // --- splits (F-43) ---

    /// One leg of a split as `fetch_fills` builds it: a `Sell` removes the
    /// broker's old shares, a `Buy` adds its new ones.
    fn split_leg(ts: i64, id: &str, inst: &str, side: Side, qty: &str) -> Fill {
        Fill {
            ts_ns: ts,
            source: FillSource::Split(id.into()),
            instrument_id: inst.into(),
            side,
            qty: dec(qty),
            price: Decimal::ZERO,
            strategy: None,
        }
    }

    /// A 2:1 split doubles the shares and halves their price: nothing is
    /// realized at the split, and the sale realizes what the cash says.
    #[test]
    fn a_split_realizes_nothing_and_keeps_the_cost() {
        let before_sale = vec![
            fill(1, "o1", "X.US", Side::Buy, "10", "100", Some("a")),
            split_leg(2, "rm", "X.US", Side::Sell, "10"),
            split_leg(2, "add", "X.US", Side::Buy, "20"),
        ];
        assert!(
            realized_pnl_by_id(&before_sale).is_empty(),
            "a split sells nothing"
        );
        let mut fills = before_sale;
        fills.push(fill(3, "o2", "X.US", Side::Sell, "20", "55", None));
        // $1,000 paid, $1,100 back.
        assert_eq!(realized_pnl_by_id(&fills).get("a"), Some(&dec("100")));
    }

    /// AMTD, 2026-10-19: 10 bought at $25, then a 1:60 reverse split left
    /// 0.166666667 shares (Alpaca's legs: REMOVE 10, ADD 0.166666667). The
    /// $250 cost stays with the 0.166666667 shares, so selling them at $28.67
    /// realizes what the account actually lost, about -$245.22. Booking the
    /// REMOVE leg as a zero-price sale instead realized -$250 at the split.
    #[test]
    fn a_reverse_split_carries_the_whole_cost_to_the_remaining_shares() {
        let fills = vec![
            fill(1, "o1", "AMTD.US", Side::Buy, "10", "25", Some("a")),
            split_leg(2, "rm", "AMTD.US", Side::Sell, "10"),
            split_leg(2, "add", "AMTD.US", Side::Buy, "0.166666667"),
            fill(3, "o2", "AMTD.US", Side::Sell, "0.166666667", "28.67", None),
        ];
        let realized = realized_pnl_by_id(&fills)["a"];
        let cash = dec("0.166666667") * dec("28.67") - dec("250");
        assert!(
            (realized - cash).abs() < dec("0.000001"),
            "{realized} vs {cash}"
        );
    }

    /// Alpaca's AMTD ids sort the ADD leg (`…::4972…`) before the REMOVE leg
    /// (`…::c815…`), at one posting time. The split applies once, as a whole,
    /// whichever leg the walk meets first.
    #[test]
    fn a_splits_legs_apply_once_in_either_order() {
        let run = |remove_id: &str, add_id: &str| {
            realized_pnl_by_id(&[
                fill(1, "o1", "X.US", Side::Buy, "10", "100", Some("a")),
                split_leg(2, remove_id, "X.US", Side::Sell, "10"),
                split_leg(2, add_id, "X.US", Side::Buy, "20"),
                fill(3, "o2", "X.US", Side::Sell, "20", "55", None),
            ])
        };
        assert_eq!(run("c815", "4972"), run("4972", "c815"));
        assert_eq!(run("c815", "4972").get("a"), Some(&dec("100")));
    }

    /// Each lot keeps its opener and its place in the queue: the oldest lot
    /// still closes first, at its own rescaled price.
    #[test]
    fn a_split_keeps_each_lot_with_its_opener() {
        let fills = vec![
            fill(1, "o1", "X.US", Side::Buy, "5", "100", Some("a")),
            fill(2, "o2", "X.US", Side::Buy, "5", "110", Some("b")),
            split_leg(3, "rm", "X.US", Side::Sell, "10"),
            split_leg(3, "add", "X.US", Side::Buy, "20"),
            fill(4, "o3", "X.US", Side::Sell, "10", "60", None),
        ];
        let pnl = realized_pnl_by_id(&fills);
        assert_eq!(pnl.get("a"), Some(&dec("100")), "10 @ 50 sold at 60");
        assert_eq!(pnl.get("b"), None, "b's lot is still open");
    }

    /// Account-wide P&L drops synthetic fills before the walk; a split must
    /// survive that, or the lots would sell at their pre-split size.
    #[test]
    fn account_wide_pnl_applies_the_split_too() {
        let fills = vec![
            fill(1, "o1", "X.US", Side::Buy, "10", "100", None),
            split_leg(2, "rm", "X.US", Side::Sell, "10"),
            split_leg(2, "add", "X.US", Side::Buy, "20"),
            fill(3, "o2", "X.US", Side::Sell, "20", "55", None),
        ];
        assert!(!FillSource::Split("s".into()).is_synthetic());
        assert_eq!(
            realized_pnl_by_instrument(&fills).get("X.US"),
            Some(&dec("100"))
        );
    }

    /// `is_synthetic`'s contract is "moved no money and touched no broker".
    /// A fee-in-kind fill did BOTH, so it must not be swept in with `Handover`.
    #[test]
    fn a_fee_in_kind_source_is_not_synthetic() {
        assert!(!FillSource::FeeInKind("cfee-1".into()).is_synthetic());
        assert!(FillSource::Handover(1).is_synthetic());
    }

    #[test]
    fn fee_in_kind_sort_key_is_deterministic_and_distinct_from_an_order() {
        assert_eq!(
            FillSource::FeeInKind("cfee-1".into()).sort_key(),
            "feeinkind:cfee-1"
        );
        assert_ne!(
            FillSource::FeeInKind("cfee-1".into()).sort_key(),
            FillSource::Order("cfee-1".into()).sort_key()
        );
    }

    /// Handover sort keys order numerically, not lexicographically: without the
    /// zero-padding, handover 10 would sort before handover 9 and two
    /// handovers' close/open pairs at the same ts_ns could interleave.
    #[test]
    fn handover_sort_keys_order_numerically() {
        assert!(FillSource::Handover(9).sort_key() < FillSource::Handover(10).sort_key());
        assert!(FillSource::Handover(2).sort_key() < FillSource::Handover(100).sort_key());
    }

    // --- Handover replay (R-BL5 slice 4) --------------------------------
    //
    // A handover expands into a synthetic PAIR at the mark: one fill consuming
    // the old version's lots, one opening equivalent lots for the new version.
    // Note there is no engine change behind any of this -- that is the whole
    // point of modelling the handover as a real transfer rather than as an
    // exception in the money math.

    /// Build the two synthetic fills a handover row replays into. Mirrors
    /// `leaderboard::fetch_fills`'s construction exactly; if the two ever
    /// disagree, these tests are asserting something the engine never sees.
    fn handover_pair(
        hid: i64,
        ts: i64,
        inst: &str,
        qty: &str,
        mark: &str,
        from: StrategyKey,
        to: StrategyKey,
    ) -> Vec<Fill> {
        let q: Decimal = dec(qty);
        // A long (qty > 0) is consumed by a Sell and reopened by a Buy; a short
        // inverts both.
        let (close_side, open_side) = if q > Decimal::ZERO {
            (Side::Sell, Side::Buy)
        } else {
            (Side::Buy, Side::Sell)
        };
        vec![
            Fill {
                ts_ns: ts,
                source: FillSource::Handover(hid * 2),
                instrument_id: inst.into(),
                side: close_side,
                qty: q.abs(),
                price: dec(mark),
                strategy: Some(from),
            },
            Fill {
                ts_ns: ts,
                source: FillSource::Handover(hid * 2 + 1),
                instrument_id: inst.into(),
                side: open_side,
                qty: q.abs(),
                price: dec(mark),
                strategy: Some(to),
            },
        ]
    }

    fn v(id: &str, version: i32) -> StrategyKey {
        StrategyKey {
            id: id.into(),
            version: Some(version),
        }
    }

    /// Transfer at fair value: the OLD version books everything up to the mark,
    /// and the NEW version starts from zero there. A close AT the mark
    /// immediately afterwards attributes exactly zero to the new version.
    ///
    /// Under plain FIFO — no handover — the entire 50 would instead land on v2,
    /// because P&L accrues to whoever opened the lot. That is precisely the
    /// contradiction the synthetic transfer resolves.
    #[test]
    fn a_handover_then_a_close_at_the_mark_attributes_zero_to_the_new_version() {
        let (v2, v3) = (v("r", 2), v("r", 3));
        let mut fills = vec![keyed_fill(
            1,
            "o1",
            "X",
            Side::Buy,
            "1",
            "100",
            Some(v2.clone()),
        )];
        fills.extend(handover_pair(
            10,
            2,
            "X",
            "1",
            "150",
            v2.clone(),
            v3.clone(),
        ));
        fills.push(keyed_fill(3, "o2", "X", Side::Sell, "1", "150", None));

        let pnl = realized_pnl_by_strategy(&fills);
        assert_eq!(
            pnl.get(&v2),
            Some(&dec("50")),
            "the old version books its gain up to the mark"
        );
        assert_eq!(
            pnl.get(&v3),
            Some(&dec("0")),
            "the new version measures its delta FROM the mark, so a close there is zero"
        );
    }

    /// A SHORT handover carries the correct sign. B4-C1 is a standing reminder
    /// that the short path gets less exercise than the long one, and sign
    /// errors are where its bugs live.
    #[test]
    fn a_short_handover_attributes_with_the_correct_sign() {
        let (v2, v3) = (v("r", 2), v("r", 3));
        // v2 opens short 1 @ 100. Handover marks at 90 (a 10 gain on a short).
        let mut fills = vec![keyed_fill(
            1,
            "o1",
            "X",
            Side::Sell,
            "1",
            "100",
            Some(v2.clone()),
        )];
        fills.extend(handover_pair(
            10,
            2,
            "X",
            "-1",
            "90",
            v2.clone(),
            v3.clone(),
        ));
        // v3 then covers at 80: another 10 gain, and it belongs to v3.
        fills.push(keyed_fill(3, "o2", "X", Side::Buy, "1", "80", None));

        let pnl = realized_pnl_by_strategy(&fills);
        assert_eq!(
            pnl.get(&v2),
            Some(&dec("10")),
            "short 100 -> 90 is +10 to v2"
        );
        assert_eq!(
            pnl.get(&v3),
            Some(&dec("10")),
            "short 90 -> 80 is +10 to v3"
        );
    }

    /// THE property that protects the leaderboard: a handover SPLITS a total
    /// between two versions, it never CHANGES it. The row an operator sees must
    /// not move merely because a version flipped.
    #[test]
    fn a_handover_never_changes_the_per_id_total() {
        let (v2, v3) = (v("r", 2), v("r", 3));
        let without = vec![
            keyed_fill(1, "o1", "X", Side::Buy, "1", "100", Some(v2.clone())),
            keyed_fill(3, "o2", "X", Side::Sell, "1", "180", None),
        ];
        let mut with = vec![keyed_fill(
            1,
            "o1",
            "X",
            Side::Buy,
            "1",
            "100",
            Some(v2.clone()),
        )];
        with.extend(handover_pair(10, 2, "X", "1", "150", v2, v3));
        with.push(keyed_fill(3, "o2", "X", Side::Sell, "1", "180", None));

        assert_eq!(
            realized_pnl_by_id(&without),
            realized_pnl_by_id(&with),
            "the per-strategy total is invariant under a handover"
        );
    }

    /// A handover at the ENTRY price gives the old version nothing and the new
    /// version everything the position subsequently earns — the boundary case
    /// of the rule above.
    #[test]
    fn a_handover_at_the_entry_price_gives_the_old_version_zero() {
        let (v2, v3) = (v("r", 2), v("r", 3));
        let mut fills = vec![keyed_fill(
            1,
            "o1",
            "X",
            Side::Buy,
            "1",
            "100",
            Some(v2.clone()),
        )];
        fills.extend(handover_pair(
            10,
            2,
            "X",
            "1",
            "100",
            v2.clone(),
            v3.clone(),
        ));
        fills.push(keyed_fill(3, "o2", "X", Side::Sell, "1", "130", None));

        let pnl = realized_pnl_by_strategy(&fills);
        assert_eq!(pnl.get(&v2), Some(&dec("0")));
        assert_eq!(pnl.get(&v3), Some(&dec("30")));
    }

    /// A partial exit AFTER a handover needs no extra rule: the position
    /// re-based wholesale, so any later close matches new-version lots.
    #[test]
    fn a_partial_close_after_a_handover_matches_new_version_lots_only() {
        let (v2, v3) = (v("r", 2), v("r", 3));
        let mut fills = vec![keyed_fill(
            1,
            "o1",
            "X",
            Side::Buy,
            "2",
            "100",
            Some(v2.clone()),
        )];
        fills.extend(handover_pair(
            10,
            2,
            "X",
            "2",
            "150",
            v2.clone(),
            v3.clone(),
        ));
        fills.push(keyed_fill(3, "o2", "X", Side::Sell, "1", "170", None));

        let pnl = realized_pnl_by_strategy(&fills);
        assert_eq!(pnl.get(&v2), Some(&dec("100")), "2 units * (150-100)");
        assert_eq!(pnl.get(&v3), Some(&dec("20")), "1 unit * (170-150)");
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
                    source: FillSource::Order(format!("o{i}")),
                    instrument_id: "X".into(),
                    side: if *qty > 0 { Side::Buy } else { Side::Sell },
                    qty: Decimal::from(qty.abs()),
                    price: Decimal::from(*price),
                    strategy: Some(StrategyKey::unversioned("s")),
                })
                .collect();

            let naive: Decimal = fills.iter().fold(Decimal::ZERO, |acc, f| {
                let notional = f.qty * f.price;
                match f.side {
                    Side::Sell => acc + notional,
                    Side::Buy => acc - notional,
                }
            });

            let pnl = realized_pnl_by_id(&fills);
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
            let pnl = realized_pnl_by_id(&fills);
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
            let pnl = realized_pnl_by_id(&fills);
            prop_assert_eq!(pnl.get("s"), Some(&expected));
        }
    }

    /// A batch of fills across a few instruments/strategies, each with a
    /// distinct `ts_ns` (its index) so the (ts_ns, source) sort is
    /// order-independent regardless of the order the Vec is handed in. Keys
    /// carry a MIX of versions and `None`, so anything asserted over these
    /// covers the versioned and unversioned buckets together.
    fn arbitrary_fills() -> impl Strategy<Value = Vec<Fill>> {
        prop::collection::vec(
            (
                prop_oneof![Just(Side::Buy), Just(Side::Sell)],
                1i64..=1000,
                1i64..=1000,
                prop_oneof![Just("BTC"), Just("ETH"), Just("SOL")],
                prop_oneof![Just(None::<&str>), Just(Some("a")), Just(Some("b"))],
                prop_oneof![Just(None::<i32>), Just(Some(1)), Just(Some(2))],
            ),
            2..12,
        )
        .prop_map(|rows| {
            rows.into_iter()
                .enumerate()
                .map(|(i, (side, qty, price, inst, strat, version))| Fill {
                    ts_ns: i as i64,
                    source: FillSource::Order(format!("o{i}")),
                    instrument_id: inst.to_string(),
                    side,
                    qty: Decimal::from(qty),
                    price: Decimal::from(price),
                    strategy: strat.map(|s| StrategyKey {
                        id: s.to_string(),
                        version,
                    }),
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

    proptest! {
        // THE compatibility property for R-BL5's finer key. The leaderboard
        // lists strategies, not versions, so it sums across versions for its
        // row — and that sum must not move for ANY data because versioning was
        // introduced. Versions only label buckets; they never affect lot
        // matching, so erasing every version must leave the per-id totals
        // byte-identical. If this ever fails, the version has leaked into the
        // money arithmetic, which it must never do.
        #[test]
        fn per_id_totals_are_invariant_under_erasing_versions(fills in arbitrary_fills()) {
            let with_versions = realized_pnl_by_id(&fills);
            let erased: Vec<Fill> = fills
                .iter()
                .cloned()
                .map(|mut f| {
                    f.strategy = f.strategy.map(|k| StrategyKey::unversioned(k.id));
                    f
                })
                .collect();
            prop_assert_eq!(with_versions, realized_pnl_by_id(&erased));
        }
    }

    proptest! {
        // Gap #34: the strategy page's per-version rows are the leaderboard's
        // figure split, never a second computation. For every id they sum to
        // `realized_pnl_by_id`, the newest version comes first, and the
        // unrecorded bucket is last and stays `None`.
        #[test]
        fn per_version_rows_sum_to_the_leaderboard_figure(fills in arbitrary_fills()) {
            let by_id = realized_pnl_by_id(&fills);
            let by_key = realized_pnl_by_strategy(&fills);
            for id in ["a", "b", "never-traded"] {
                let rows = realized_pnl_versions_of(&fills, id);
                let sum: Decimal = rows.iter().map(|(_, p)| *p).sum();
                prop_assert_eq!(sum, by_id.get(id).copied().unwrap_or(Decimal::ZERO));
                // Row for row, the bucket's own figure: `None` is never
                // read back as v1 or any other version.
                for (version, pnl) in &rows {
                    let key = StrategyKey { id: id.to_string(), version: *version };
                    prop_assert_eq!(by_key.get(&key), Some(pnl));
                }
                let versions: Vec<Option<i32>> = rows.iter().map(|(v, _)| *v).collect();
                let mut expected = versions.clone();
                expected.sort_by_key(|v| (v.is_none(), std::cmp::Reverse(*v)));
                prop_assert_eq!(&versions, &expected);
                let unrecorded = versions.iter().filter(|v| v.is_none()).count();
                prop_assert!(unrecorded <= 1);
                prop_assert_eq!(
                    unrecorded == 1,
                    by_key.contains_key(&StrategyKey::unversioned(id))
                );
            }
        }
    }

    /// A version that only opened has no row; the unrecorded bucket is its own
    /// row and sorts after every recorded version.
    #[test]
    fn per_version_rows_skip_open_only_versions_and_keep_unrecorded_last() {
        let v = |n: i32| {
            Some(StrategyKey {
                id: "s".into(),
                version: Some(n),
            })
        };
        let fills = vec![
            keyed_fill(1, "o1", "X", Side::Buy, "1", "100", v(1)),
            keyed_fill(2, "o2", "X", Side::Sell, "1", "110", None),
            keyed_fill(
                3,
                "o3",
                "Y",
                Side::Buy,
                "1",
                "50",
                Some(StrategyKey::unversioned("s")),
            ),
            keyed_fill(4, "o4", "Y", Side::Sell, "1", "45", None),
            keyed_fill(5, "o5", "Z", Side::Buy, "1", "10", v(3)),
            keyed_fill(6, "o6", "W", Side::Buy, "2", "10", v(2)),
            keyed_fill(7, "o7", "W", Side::Sell, "2", "10", None),
        ];
        assert_eq!(
            realized_pnl_versions_of(&fills, "s"),
            vec![(Some(2), dec("0")), (Some(1), dec("10")), (None, dec("-5"))],
            "v3 only opened, so it has no row; v2 closed flat, so it does"
        );
        assert!(realized_pnl_versions_of(&fills, "other").is_empty());
    }

    proptest! {
        // Money arithmetic must never panic, and a handover at price P followed
        // by a close at P attributes EXACTLY zero to the new version -- for any
        // entry and any mark, not just the hand-picked pair above.
        #[test]
        fn handover_then_close_at_the_mark_is_always_zero(
            entry in 1i64..=1000, mark in 1i64..=1000, qty in 1i64..=100
        ) {
            let (v2, v3) = (v("r", 2), v("r", 3));
            let q = qty.to_string();
            let mut fills = vec![
                keyed_fill(1, "o1", "X", Side::Buy, &q, &entry.to_string(), Some(v2.clone())),
            ];
            fills.extend(handover_pair(10, 2, "X", &q, &mark.to_string(), v2, v3.clone()));
            fills.push(keyed_fill(3, "o2", "X", Side::Sell, &q, &mark.to_string(), None));

            let pnl = realized_pnl_by_strategy(&fills);
            prop_assert_eq!(pnl.get(&v3), Some(&Decimal::ZERO));
        }
    }

    proptest! {
        // The split-not-change property, over arbitrary geometry: inserting a
        // handover at ANY mark leaves the per-id total identical to the same
        // round trip without one. If this fails, a version flip moved the number
        // an operator sees on the leaderboard.
        #[test]
        fn a_handover_at_any_mark_preserves_the_per_id_total(
            entry in 1i64..=1000, mark in 1i64..=1000, exit in 1i64..=1000
        ) {
            let (v2, v3) = (v("r", 2), v("r", 3));
            let without = vec![
                keyed_fill(1, "o1", "X", Side::Buy, "1", &entry.to_string(), Some(v2.clone())),
                keyed_fill(3, "o2", "X", Side::Sell, "1", &exit.to_string(), None),
            ];
            let mut with = vec![
                keyed_fill(1, "o1", "X", Side::Buy, "1", &entry.to_string(), Some(v2.clone())),
            ];
            with.extend(handover_pair(10, 2, "X", "1", &mark.to_string(), v2, v3));
            with.push(keyed_fill(3, "o2", "X", Side::Sell, "1", &exit.to_string(), None));

            prop_assert_eq!(realized_pnl_by_id(&without), realized_pnl_by_id(&with));
        }
    }

    // --- Multi-strategy same-instrument FIFO split ----------------------
    //
    // The tests above all use a SINGLE strategy per book (or different
    // strategies on different instruments), so they only ever check the
    // SUM of realized P&L, never the per-strategy SPLIT. That leaves the
    // core money-attribution axis of this engine uncovered: when strategy
    // A opens a lot, then strategy B opens a lot on the SAME instrument, a
    // partial closing fill must credit A first (FIFO = oldest lot first).
    // The tests below close that gap with an independent naive reference.

    fn strategy_id_choice() -> impl Strategy<Value = &'static str> {
        prop_oneof![Just("a"), Just("b"), Just("c")]
    }

    fn opt_strategy_id_choice() -> impl Strategy<Value = Option<&'static str>> {
        prop_oneof![
            Just(None::<&'static str>),
            Just(Some("a")),
            Just(Some("b")),
            Just(Some("c")),
        ]
    }

    /// (qty, price, strategy_id) for an opening fill in the multi-strategy
    /// scenario below — the opener is always tagged.
    type OpenRow = (i64, i64, &'static str);
    /// (qty, price, strategy_id) for a reducing fill — may be untagged,
    /// simulating a broker-generated bracket/OCO close leg.
    type CloseRow = (i64, i64, Option<&'static str>);

    /// A random same-instrument scenario: 2-5 opening buys, each tagged
    /// with one of three distinct strategy ids, followed by 1-3 reducing
    /// sells (tagged or untagged, simulating bracket close legs). Closing
    /// qtys are clamped to the total opened qty so the book only ever
    /// partially or fully drains here — flip-through-zero across distinct
    /// strategies is covered separately by the example test below.
    fn multi_strategy_same_instrument_scenario(
    ) -> impl Strategy<Value = (Vec<OpenRow>, Vec<CloseRow>)> {
        (
            prop::collection::vec((1i64..=1000, 1i64..=1000, strategy_id_choice()), 2..=5),
            prop::collection::vec((1i64..=1000, 1i64..=1000, opt_strategy_id_choice()), 1..=3),
        )
            .prop_filter_map(
                "clamp closing qtys to the total opened qty; drop scenarios with no close",
                |(opens, raw_closes)| {
                    let total_open: i64 = opens.iter().map(|(q, _, _)| *q).sum();
                    let mut budget = total_open;
                    let mut closes = Vec::new();
                    for (q, p, s) in raw_closes {
                        if budget <= 0 {
                            break;
                        }
                        let actual = q.min(budget);
                        closes.push((actual, p, s));
                        budget -= actual;
                    }
                    if closes.is_empty() {
                        None
                    } else {
                        Some((opens, closes))
                    }
                },
            )
    }

    proptest! {
        // Split (not just sum): several strategies open sequential lots on
        // the SAME instrument, then reducing fills partially/fully drain
        // them. The per-strategy split the engine reports must match an
        // independent naive FIFO reference built by hand in this test —
        // a VecDeque drained oldest-first, accruing matched*(close-open)
        // to each drained lot's own strategy.
        #[test]
        fn multi_strategy_partial_drain_matches_naive_fifo_reference(
            (opens, closes) in multi_strategy_same_instrument_scenario()
        ) {
            let mut fills = Vec::new();
            for (i, (qty, price, strat)) in opens.iter().enumerate() {
                fills.push(fill(
                    i as i64,
                    &format!("o{i}"),
                    "X",
                    Side::Buy,
                    &qty.to_string(),
                    &price.to_string(),
                    Some(strat),
                ));
            }
            let base = opens.len();
            for (i, (qty, price, strat)) in closes.iter().enumerate() {
                fills.push(fill(
                    (base + i) as i64,
                    &format!("c{i}"),
                    "X",
                    Side::Sell,
                    &qty.to_string(),
                    &price.to_string(),
                    *strat,
                ));
            }

            // Naive independent reference: same oldest-first drain, written
            // by hand rather than calling the engine. Long-only book (every
            // open is a buy), so direction is always +1.
            let mut book: VecDeque<(Decimal, Decimal, String)> = VecDeque::new();
            for (qty, price, strat) in &opens {
                book.push_back((Decimal::from(*qty), Decimal::from(*price), (*strat).to_string()));
            }
            let mut naive: BTreeMap<String, Decimal> = BTreeMap::new();
            for (qty, price, _strat) in &closes {
                let mut remaining = Decimal::from(*qty);
                let close_price = Decimal::from(*price);
                while remaining > Decimal::ZERO {
                    let Some(front) = book.front_mut() else { break };
                    let matched = remaining.min(front.0);
                    let realized = matched * (close_price - front.1);
                    *naive.entry(front.2.clone()).or_insert(Decimal::ZERO) += realized;
                    front.0 -= matched;
                    remaining -= matched;
                    if front.0 <= Decimal::ZERO {
                        book.pop_front();
                    }
                }
            }

            let pnl = realized_pnl_by_id(&fills);
            prop_assert_eq!(pnl, naive);
        }
    }

    #[test]
    fn flip_through_zero_attributes_leftover_to_flipping_fills_own_strategy() {
        // "a" opens long 2@100. A reducing sell of 3 (tagged "b") drains
        // a's 2-lot (realized +40 to "a") and, because it overshoots the
        // open book, flips the book short by 1 unit at the fill's own
        // price (120) — that leftover lot must be tagged with "b" (the
        // FLIPPING fill's own strategy), never with "a" (the original
        // opener). A later fill (strategy "c") then closes that leftover
        // short: the resulting -10 P&L must land on "b", not on "a" (the
        // original opener of the drained long lot) and not on "c"
        // (whoever happened to close it).
        let fills = vec![
            fill(1, "o1", "X", Side::Buy, "2", "100", Some("a")),
            fill(2, "o2", "X", Side::Sell, "3", "120", Some("b")),
            fill(3, "o3", "X", Side::Buy, "1", "130", Some("c")),
        ];
        let pnl = realized_pnl_by_id(&fills);
        assert_eq!(pnl.get("a"), Some(&dec("40")));
        assert_eq!(pnl.get("b"), Some(&dec("-10")));
        assert_eq!(pnl.get("c"), None);
    }

    // ---- F-14: realized P&L per instrument, account-wide -------------------

    #[test]
    fn per_instrument_sums_the_same_closes_the_strategy_view_does() {
        let fills = vec![
            fill(1, "o1", "BTC-USD.X", Side::Buy, "1", "100", Some("a")),
            fill(2, "o2", "BTC-USD.X", Side::Sell, "1", "120", None),
            fill(3, "o3", "AAPL.US", Side::Buy, "2", "10", Some("b")),
            fill(4, "o4", "AAPL.US", Side::Sell, "2", "9", None),
        ];
        let by_inst = realized_pnl_by_instrument(&fills);
        assert_eq!(by_inst.get("BTC-USD.X"), Some(&dec("20")));
        assert_eq!(by_inst.get("AAPL.US"), Some(&dec("-2")));
    }

    /// P&L on a lot no strategy ever owned still belongs to the instrument.
    /// The strategy view drops it by design (there is no key to credit); the
    /// account view must NOT, or the panel's per-symbol rows would silently
    /// omit every manual and externally-placed order — the `origin = 3` rows
    /// migration 0015 keeps precisely because they moved this account.
    #[test]
    fn untagged_lots_count_for_the_instrument_though_no_strategy_owns_them() {
        let fills = vec![
            fill(1, "o1", "SPY.US", Side::Buy, "1", "100", None),
            fill(2, "o2", "SPY.US", Side::Sell, "1", "115", None),
        ];
        assert_eq!(realized_pnl_by_strategy(&fills).len(), 0);
        assert_eq!(
            realized_pnl_by_instrument(&fills).get("SPY.US"),
            Some(&dec("15"))
        );
    }

    /// The trap this function exists to avoid, and it only shows while the
    /// position is STILL OPEN. `old` bought at 100 and handed over at a mark of
    /// 150 having sold nothing. Per strategy that +50 is real and load-bearing —
    /// dividing the two versions is the handover's whole job. Account-wide the
    /// broker still holds the position, so realized P&L must be zero.
    ///
    /// Mutation-checked: removing the `is_synthetic` filter makes this report
    /// +50 on an account that flattened nothing.
    #[test]
    fn a_handover_on_an_open_position_realizes_nothing_account_wide() {
        let mut fills = vec![fill(1, "o1", "X", Side::Buy, "1", "100", Some("old"))];
        fills.extend(handover_pair(
            7,
            2,
            "X",
            "1",
            "150",
            StrategyKey::unversioned("old"),
            StrategyKey::unversioned("new"),
        ));

        assert_eq!(
            realized_pnl_by_id(&fills).get("old"),
            Some(&dec("50")),
            "the strategy view MUST still see the handover"
        );
        assert!(
            realized_pnl_by_instrument(&fills).is_empty(),
            "nothing was sold, so nothing is realized: {:?}",
            realized_pnl_by_instrument(&fills)
        );
    }

    /// Once the position really closes the two views agree on the total, because
    /// the handover pair telescopes: consume-at-mark plus open-at-mark nets out.
    /// This documents the conservation rather than pinning the filter — it
    /// passes either way, which is exactly why the test above exists.
    #[test]
    fn after_a_real_close_the_handover_has_telescoped_away() {
        let mut fills = vec![fill(1, "o1", "X", Side::Buy, "1", "100", Some("old"))];
        fills.extend(handover_pair(
            7,
            2,
            "X",
            "1",
            "150",
            StrategyKey::unversioned("old"),
            StrategyKey::unversioned("new"),
        ));
        fills.push(fill(3, "o2", "X", Side::Sell, "1", "120", None));

        // Bought at 100, sold at 120 -- whatever happened to the attribution.
        assert_eq!(
            realized_pnl_by_instrument(&fills).get("X"),
            Some(&dec("20"))
        );
        let by_strat = realized_pnl_by_id(&fills);
        assert_eq!(by_strat.get("old"), Some(&dec("50")));
        assert_eq!(by_strat.get("new"), Some(&dec("-30")));
    }

    /// An in-kind broker fee is NOT synthetic — the broker really took that
    /// quantity — so it must survive into the account view. Sweeping it out
    /// with handovers would silently drop ~0.25% per crypto side, which is the
    /// class of defect B5-BL9 exists to close.
    #[test]
    fn an_in_kind_fee_is_kept_by_the_account_view() {
        let fee = Fill {
            ts_ns: 2,
            source: FillSource::FeeInKind("cfee-1".into()),
            instrument_id: "BTC-USD.X".into(),
            side: Side::Sell,
            qty: dec("0.5"),
            price: dec("100"),
            strategy: None,
        };
        let fills = vec![
            fill(1, "o1", "BTC-USD.X", Side::Buy, "1", "100", Some("a")),
            fee,
        ];
        // The shave closes half the lot at cost: zero P&L, but the lot is
        // consumed, which is the whole point of recording it.
        assert_eq!(
            realized_pnl_by_instrument(&fills).get("BTC-USD.X"),
            Some(&dec("0.0"))
        );
    }

    #[test]
    fn an_instrument_that_never_closed_a_lot_has_no_row() {
        let fills = vec![fill(1, "o1", "ETH-USD.X", Side::Buy, "1", "100", Some("a"))];
        assert!(realized_pnl_by_instrument(&fills).is_empty());
    }
}
