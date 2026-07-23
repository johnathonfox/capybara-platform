//! The simulated broker book: cash + positions (long or short), equity
//! mark-to-market, day_start/peak equity tracking (for spec-engine's kill
//! switches, fed via `EvalCtx`), and completed-trade emission.
//!
//! Short representation (design doc short-geometry table): a short position
//! is stored as a NEGATIVE `qty`. This needs zero changes to the cash/equity/
//! pnl arithmetic below — `cash -= qty*price + fee` on entry already CREDITS
//! cash when `qty` is negative (selling short), `cash += qty*price - fee` on
//! exit already DEBITS cash (buying to cover), and
//! `pnl = (exit - entry) * qty` already comes out positive when a short's
//! exit price is below its entry price. Only the FILL-LEVEL computation
//! (`fills.rs`, direction-aware stop/trailing/take-profit levels and a
//! signed `qty` out of `resolve_enter`) and trailing-extreme direction
//! (`update_trailing_high` below) are short-aware; this module's own
//! arithmetic is unchanged from its original long-only form.

use rust_decimal::Decimal;
use serde::Serialize;
use spec_engine::ExitReason;

/// One simulated fill the engine applies to the `Portfolio`. Produced by
/// `fills::resolve_enter`/`resolve_exit` (Task 4).
#[derive(Debug, Clone, PartialEq)]
pub enum Fill {
    Entry {
        symbol: String,
        qty: Decimal,
        price: Decimal,
        fee: Decimal,
        ts_ns: i64,
    },
    /// A fixed-notional accumulating buy (DCA cadence firing). Distinct from
    /// `Entry`: `apply_fill` merges this into any existing same-symbol position via
    /// a qty-weighted average instead of always opening a fresh one.
    Buy {
        symbol: String,
        qty: Decimal,
        price: Decimal,
        fee: Decimal,
        ts_ns: i64,
    },
    Exit {
        symbol: String,
        qty: Decimal,
        price: Decimal,
        fee: Decimal,
        reason: ExitReason,
        ts_ns: i64,
    },
    /// No cash/position effect — recorded by the caller (Task 5) for
    /// diagnostics, never applied.
    Skipped { symbol: String, reason: String },
}

/// A completed round-trip, emitted by `Portfolio::apply_fill` when an
/// `Exit` fill closes a position. `pnl` is net of both entry and exit fees:
/// `(exit_price - entry_price) * qty - exit_fee - entry_fee`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Trade {
    pub symbol: String,
    pub entry_ts_ns: i64,
    pub entry_price: Decimal,
    pub exit_ts_ns: i64,
    pub exit_price: Decimal,
    pub qty: Decimal,
    pub pnl: Decimal,
    pub reason: ExitReason,
}

/// One currently-open simulated position.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SimPosition {
    pub symbol: String,
    pub qty: Decimal,
    pub avg_price: Decimal,
    pub entry_ts_ns: i64,
    pub entry_fee: Decimal,
    /// Running favorable extreme of bar closes since entry — the running MAX
    /// for a long (`qty > 0`), the running MIN for a short (`qty < 0`);
    /// mirrors spec-engine's own `PositionTrack.trailing_extreme` update rule
    /// (short-geometry table: a short's trailing stop measures its distance
    /// from a running LOW, not a running high). Initialized to the fill
    /// price on entry. Field name kept as `trailing_high` (not renamed to
    /// `trailing_extreme`) to avoid churn across existing call sites/tests —
    /// the doc comment is the source of truth on what it tracks per side.
    pub trailing_high: Decimal,
}

/// UTC-day width in nanoseconds, for `day_start_equity` rollover detection.
const NS_PER_DAY: i64 = 86_400_000_000_000;

#[derive(Debug, Clone, PartialEq)]
pub struct Portfolio {
    pub cash: Decimal,
    pub positions: Vec<SimPosition>,
    pub day_start_equity: Decimal,
    pub peak_equity: Decimal,
    current_day: Option<i64>,
}

impl Portfolio {
    pub fn new(starting_capital: Decimal) -> Self {
        Self {
            cash: starting_capital,
            positions: Vec::new(),
            day_start_equity: starting_capital,
            peak_equity: starting_capital,
            current_day: None,
        }
    }

    /// Mark-to-market equity for a single-symbol backtest (Task-list
    /// assumption #7): `cash + qty * mark` for any open position in
    /// `symbol`, `cash` alone if flat.
    pub fn equity(&self, symbol: &str, mark: Decimal) -> Decimal {
        let position_value = self
            .positions
            .iter()
            .filter(|p| p.symbol == symbol)
            .fold(Decimal::ZERO, |acc, p| acc + p.qty * mark);
        self.cash + position_value
    }

    /// Roll `day_start_equity` forward on a UTC-day change (from `ts_ns`)
    /// and extend `peak_equity`. Call once per bar, after `equity_now` is
    /// known, before building `EvalCtx`.
    pub fn mark_day_and_peak(&mut self, ts_ns: i64, equity_now: Decimal) {
        let day = ts_ns.div_euclid(NS_PER_DAY);
        if self.current_day != Some(day) {
            self.current_day = Some(day);
            self.day_start_equity = equity_now;
        }
        self.peak_equity = self.peak_equity.max(equity_now);
    }

    /// Advance `trailing_high` for any open position in `symbol` using this
    /// bar's close: the running MAX for a long, the running MIN for a short
    /// (direction inferred from `qty`'s sign — negative is short, per this
    /// module's short representation). No-op if flat.
    pub fn update_trailing_high(&mut self, symbol: &str, bar_close: Decimal) {
        if let Some(position) = self.positions.iter_mut().find(|p| p.symbol == symbol) {
            position.trailing_high = if position.qty < Decimal::ZERO {
                position.trailing_high.min(bar_close)
            } else {
                position.trailing_high.max(bar_close)
            };
        }
    }

    pub fn position(&self, symbol: &str) -> Option<&SimPosition> {
        self.positions.iter().find(|p| p.symbol == symbol)
    }

    /// Apply one resolved `Fill`. Returns `Some(Trade)` when the fill closes
    /// a position (an `Exit` fill matching an open position), `None` for an
    /// `Entry` fill, a `Skipped` fill, or an `Exit` with no matching open
    /// position (defensive — should not happen given the engine's own
    /// bookkeeping).
    pub fn apply_fill(&mut self, fill: &Fill) -> Option<Trade> {
        match fill {
            Fill::Entry {
                symbol,
                qty,
                price,
                fee,
                ts_ns,
            } => {
                self.cash -= *qty * *price + *fee;
                self.positions.push(SimPosition {
                    symbol: symbol.clone(),
                    qty: *qty,
                    avg_price: *price,
                    entry_ts_ns: *ts_ns,
                    entry_fee: *fee,
                    trailing_high: *price,
                });
                None
            }
            Fill::Buy {
                symbol,
                qty,
                price,
                fee,
                ts_ns,
            } => {
                self.cash -= *qty * *price + *fee;
                match self.positions.iter_mut().find(|p| &p.symbol == symbol) {
                    Some(existing) => {
                        // Qty-weighted average merge — the accumulating-buy
                        // counterpart to `Entry`'s always-open-fresh behavior.
                        let old_notional = existing.qty * existing.avg_price;
                        let new_notional = *qty * *price;
                        let merged_qty = existing.qty + *qty;
                        existing.avg_price = (old_notional + new_notional) / merged_qty;
                        existing.qty = merged_qty;
                        existing.entry_fee += *fee;
                    }
                    None => {
                        self.positions.push(SimPosition {
                            symbol: symbol.clone(),
                            qty: *qty,
                            avg_price: *price,
                            entry_ts_ns: *ts_ns,
                            entry_fee: *fee,
                            trailing_high: *price,
                        });
                    }
                }
                None
            }
            Fill::Exit {
                symbol,
                qty,
                price,
                fee,
                reason,
                ts_ns,
            } => {
                let idx = self.positions.iter().position(|p| &p.symbol == symbol)?;
                let position = self.positions.remove(idx);
                self.cash += *qty * *price - *fee;
                let pnl = (*price - position.avg_price) * *qty - *fee - position.entry_fee;
                Some(Trade {
                    symbol: symbol.clone(),
                    entry_ts_ns: position.entry_ts_ns,
                    entry_price: position.avg_price,
                    exit_ts_ns: *ts_ns,
                    exit_price: *price,
                    qty: *qty,
                    pnl,
                    reason: *reason,
                })
            }
            Fill::Skipped { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_entry_fill_debits_cash_and_opens_a_position() {
        let mut portfolio = Portfolio::new(Decimal::from(100_000));

        let trade = portfolio.apply_fill(&Fill::Entry {
            symbol: "AAPL.US".to_string(),
            qty: Decimal::from(100),
            price: Decimal::from(50),
            fee: Decimal::from(5),
            ts_ns: 1000,
        });

        assert_eq!(trade, None);
        assert_eq!(portfolio.cash, Decimal::from(100_000 - 100 * 50 - 5));
        let position = portfolio.position("AAPL.US").unwrap();
        assert_eq!(position.qty, Decimal::from(100));
        assert_eq!(position.avg_price, Decimal::from(50));
        assert_eq!(position.entry_fee, Decimal::from(5));
        assert_eq!(position.trailing_high, Decimal::from(50));
    }

    #[test]
    fn apply_exit_fill_credits_cash_closes_the_position_and_returns_a_trade_with_net_pnl() {
        let mut portfolio = Portfolio::new(Decimal::from(100_000));
        portfolio.apply_fill(&Fill::Entry {
            symbol: "AAPL.US".to_string(),
            qty: Decimal::from(100),
            price: Decimal::from(50),
            fee: Decimal::from(5),
            ts_ns: 1000,
        });

        let trade = portfolio
            .apply_fill(&Fill::Exit {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(100),
                price: Decimal::from(60),
                fee: Decimal::from(6),
                reason: ExitReason::Signal,
                ts_ns: 2000,
            })
            .unwrap();

        assert_eq!(portfolio.position("AAPL.US"), None);
        // cash = 94995 (after entry) + 100*60 - 6 = 94995 + 5994 = 100989
        assert_eq!(portfolio.cash, Decimal::from(100_989));
        assert_eq!(trade.entry_price, Decimal::from(50));
        assert_eq!(trade.exit_price, Decimal::from(60));
        assert_eq!(trade.qty, Decimal::from(100));
        // pnl = (60-50)*100 - 6 - 5 = 1000 - 11 = 989
        assert_eq!(trade.pnl, Decimal::from(989));
        assert_eq!(trade.reason, ExitReason::Signal);
    }

    #[test]
    fn apply_buy_fill_opens_a_position_when_flat_and_merges_with_a_weighted_average_when_accumulating(
    ) {
        let mut portfolio = Portfolio::new(Decimal::from(100_000));

        let t1 = portfolio.apply_fill(&Fill::Buy {
            symbol: "BTC-USD.X".to_string(),
            qty: Decimal::from(12),
            price: Decimal::from(100),
            fee: Decimal::ZERO,
            ts_ns: 1000,
        });
        assert_eq!(t1, None);
        let p1 = portfolio.position("BTC-USD.X").unwrap();
        assert_eq!(p1.qty, Decimal::from(12));
        assert_eq!(p1.avg_price, Decimal::from(100));

        let t2 = portfolio.apply_fill(&Fill::Buy {
            symbol: "BTC-USD.X".to_string(),
            qty: Decimal::from(4),
            price: Decimal::from(300),
            fee: Decimal::ZERO,
            ts_ns: 2000,
        });
        assert_eq!(t2, None);
        let p2 = portfolio.position("BTC-USD.X").unwrap();
        // weighted avg: (12*100 + 4*300) / 16 = (1200+1200)/16 = 150
        assert_eq!(p2.qty, Decimal::from(16));
        assert_eq!(p2.avg_price, Decimal::from(150));
        // entry_ts_ns unchanged from the position's first fill (accumulating buys
        // never overwrite when the position first opened).
        assert_eq!(p2.entry_ts_ns, 1000);
        assert_eq!(portfolio.cash, Decimal::from(100_000 - 1200 - 1200));
    }

    #[test]
    fn equity_reflects_cash_plus_open_position_marked_at_the_given_price() {
        let mut portfolio = Portfolio::new(Decimal::from(1000));
        assert_eq!(
            portfolio.equity("AAPL.US", Decimal::from(999)),
            Decimal::from(1000)
        );

        portfolio.apply_fill(&Fill::Entry {
            symbol: "AAPL.US".to_string(),
            qty: Decimal::from(10),
            price: Decimal::from(50),
            fee: Decimal::ZERO,
            ts_ns: 0,
        });
        // cash = 500, position 10 @ mark 55 -> equity = 500 + 550 = 1050
        assert_eq!(
            portfolio.equity("AAPL.US", Decimal::from(55)),
            Decimal::from(1050)
        );
    }

    #[test]
    fn mark_day_and_peak_resets_day_start_equity_on_a_utc_day_change_and_tracks_the_running_peak() {
        let mut portfolio = Portfolio::new(Decimal::from(1000));
        let day_ns = NS_PER_DAY;

        portfolio.mark_day_and_peak(0, Decimal::from(1000));
        assert_eq!(portfolio.day_start_equity, Decimal::from(1000));
        assert_eq!(portfolio.peak_equity, Decimal::from(1000));

        portfolio.mark_day_and_peak(1000, Decimal::from(1200)); // same day
        assert_eq!(portfolio.day_start_equity, Decimal::from(1000)); // unchanged
        assert_eq!(portfolio.peak_equity, Decimal::from(1200));

        portfolio.mark_day_and_peak(day_ns, Decimal::from(900)); // next day, equity dropped
        assert_eq!(portfolio.day_start_equity, Decimal::from(900)); // reset to this bar's equity
        assert_eq!(portfolio.peak_equity, Decimal::from(1200)); // peak still stands
    }

    #[test]
    fn update_trailing_high_tracks_the_running_max_close_and_is_a_no_op_when_flat() {
        let mut portfolio = Portfolio::new(Decimal::from(1000));
        portfolio.update_trailing_high("AAPL.US", Decimal::from(999)); // no position: no-op, no panic

        portfolio.apply_fill(&Fill::Entry {
            symbol: "AAPL.US".to_string(),
            qty: Decimal::from(1),
            price: Decimal::from(100),
            fee: Decimal::ZERO,
            ts_ns: 0,
        });
        assert_eq!(
            portfolio.position("AAPL.US").unwrap().trailing_high,
            Decimal::from(100)
        );

        portfolio.update_trailing_high("AAPL.US", Decimal::from(110));
        assert_eq!(
            portfolio.position("AAPL.US").unwrap().trailing_high,
            Decimal::from(110)
        );

        portfolio.update_trailing_high("AAPL.US", Decimal::from(105)); // lower close: no regression
        assert_eq!(
            portfolio.position("AAPL.US").unwrap().trailing_high,
            Decimal::from(110)
        );
    }

    // --- Short-position tests (short-trading design doc: a short is a
    // NEGATIVE-qty position; entry CREDITS cash, cover DEBITS cash, pnl =
    // qty*(entry-exit) i.e. profit as price falls) ---

    #[test]
    fn apply_entry_fill_for_a_short_credits_cash_and_opens_a_negative_qty_position() {
        let mut portfolio = Portfolio::new(Decimal::from(100_000));

        let trade = portfolio.apply_fill(&Fill::Entry {
            symbol: "AAPL.US".to_string(),
            qty: Decimal::from(-100), // short: negative qty
            price: Decimal::from(50),
            fee: Decimal::from(5),
            ts_ns: 1000,
        });

        assert_eq!(trade, None);
        // cash = 100_000 - (-100*50) - 5 = 100_000 + 5000 - 5 = 104_995 (CREDITED)
        assert_eq!(portfolio.cash, Decimal::from(104_995));
        let position = portfolio.position("AAPL.US").unwrap();
        assert_eq!(position.qty, Decimal::from(-100));
        assert_eq!(position.avg_price, Decimal::from(50));
        assert_eq!(position.trailing_high, Decimal::from(50));
    }

    #[test]
    fn apply_exit_fill_for_a_short_debits_cash_on_cover_and_profits_when_the_price_fell() {
        let mut portfolio = Portfolio::new(Decimal::from(100_000));
        portfolio.apply_fill(&Fill::Entry {
            symbol: "AAPL.US".to_string(),
            qty: Decimal::from(-100),
            price: Decimal::from(50),
            fee: Decimal::ZERO,
            ts_ns: 1000,
        });
        // cash after entry = 100_000 + 100*50 = 105_000

        let trade = portfolio
            .apply_fill(&Fill::Exit {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(-100), // echoes the (negative) position qty
                price: Decimal::from(40), // covered cheaper than the 50 entry -> profit
                fee: Decimal::from(4),
                reason: ExitReason::Signal,
                ts_ns: 2000,
            })
            .unwrap();

        assert_eq!(portfolio.position("AAPL.US"), None);
        // cash = 105_000 + (-100*40) - 4 = 105_000 - 4000 - 4 = 100_996 (DEBITED to cover)
        assert_eq!(portfolio.cash, Decimal::from(100_996));
        assert_eq!(trade.entry_price, Decimal::from(50));
        assert_eq!(trade.exit_price, Decimal::from(40));
        assert_eq!(trade.qty, Decimal::from(-100));
        // pnl = (40-50)*(-100) - 4 - 0 = 1000 - 4 = 996: profit, price fell.
        assert_eq!(trade.pnl, Decimal::from(996));
        assert_eq!(
            trade.pnl,
            (trade.exit_price - trade.entry_price) * trade.qty - Decimal::from(4)
        );
    }

    #[test]
    fn equity_for_a_short_position_rises_as_the_mark_falls_below_entry() {
        let mut portfolio = Portfolio::new(Decimal::from(1000));
        portfolio.apply_fill(&Fill::Entry {
            symbol: "AAPL.US".to_string(),
            qty: Decimal::from(-10),
            price: Decimal::from(50),
            fee: Decimal::ZERO,
            ts_ns: 0,
        });
        // cash = 1000 + 10*50 = 1500; position value at mark=50 -> -10*50=-500 -> equity=1000 (unchanged at entry mark)
        assert_eq!(
            portfolio.equity("AAPL.US", Decimal::from(50)),
            Decimal::from(1000)
        );
        // mark falls to 40 (favorable for the short): equity = 1500 + (-10*40) = 1500-400=1100 (> 1000: profit)
        assert_eq!(
            portfolio.equity("AAPL.US", Decimal::from(40)),
            Decimal::from(1100)
        );
        // mark rises to 60 (adverse for the short): equity = 1500 + (-10*60) = 1500-600=900 (< 1000: loss)
        assert_eq!(
            portfolio.equity("AAPL.US", Decimal::from(60)),
            Decimal::from(900)
        );
    }

    #[test]
    fn update_trailing_high_tracks_the_running_min_close_for_a_short_position() {
        let mut portfolio = Portfolio::new(Decimal::from(1000));
        portfolio.apply_fill(&Fill::Entry {
            symbol: "AAPL.US".to_string(),
            qty: Decimal::from(-1),
            price: Decimal::from(100),
            fee: Decimal::ZERO,
            ts_ns: 0,
        });
        assert_eq!(
            portfolio.position("AAPL.US").unwrap().trailing_high,
            Decimal::from(100)
        );

        portfolio.update_trailing_high("AAPL.US", Decimal::from(90));
        assert_eq!(
            portfolio.position("AAPL.US").unwrap().trailing_high,
            Decimal::from(90)
        ); // running low tracks the fall

        portfolio.update_trailing_high("AAPL.US", Decimal::from(95)); // higher close: no regression of the low
        assert_eq!(
            portfolio.position("AAPL.US").unwrap().trailing_high,
            Decimal::from(90)
        );
    }
}
