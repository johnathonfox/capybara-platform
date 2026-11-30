//! The backtest loop: for each timeframe bar, resolve intents queued from
//! the previous bar into fills (no look-ahead — the constraint this module
//! exists to uphold), rebuild `EvalCtx` from the now-current `Portfolio`,
//! drive `interpreter.on_bar`, queue the new intents for next-bar
//! resolution, mark-to-market, and record.
//!
//! **Ordering note (plan assumption #1):** fills are resolved BEFORE
//! `EvalCtx` is built for this bar — not after, as the design doc's prose
//! numbering reads — so `ctx.positions` reflects the just-applied fill.
//! Otherwise spec-engine's own ctx-vs-tracked-position reconciliation
//! (`crates/spec-engine/src/interpreter.rs`, the `just_appeared_from_ctx`
//! logic) would see a position the interpreter itself believes it holds
//! missing from `ctx.positions` on the bar immediately after an entry
//! fills, and spuriously drop exit tracking for it.
//!
//! **Halt note (plan assumption #2):** a `Halt` intent is queued and
//! resolved at T+1's open exactly like `Enter`/`Exit` (via
//! `fills::resolve_exit` with `ExitReason::Signal`), not flattened
//! same-bar — the global no-look-ahead constraint is authoritative over the
//! design doc's per-bar-loop summary prose. `BacktestOutput::halted` is the
//! authoritative record of why the flatten happened.
//!
//! `run` is consumed by Task 6's `report.rs` and Task 7's `main.rs`, not
//! wired into a caller yet — hence the blanket `dead_code` allow (same
//! pattern as `fills.rs`).

use contracts::spec::Exit;
use rust_decimal::Decimal;
use serde::Serialize;
use spec_engine::{
    EvalCtx, ExitOverride, ExitReason, HaltReason, Intent, OrderSide, Position, StrategyEngine,
    WorkingOrder,
};

use crate::fills::{self, FillConfig};
use crate::portfolio::{Portfolio, SimPosition, Trade};

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct EquityPoint {
    pub ts_ns: i64,
    pub equity: Decimal,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BacktestOutput {
    pub equity_curve: Vec<EquityPoint>,
    pub trades: Vec<Trade>,
    /// Any position still open at the end of the bar stream — marked to
    /// market in the final `EquityPoint`, never force-closed (design doc).
    pub open_position: Option<SimPosition>,
    pub halted: Option<HaltReason>,
}

/// Run the backtest loop over `bars` (already rolled up to the spec's timeframe) for
/// the single `symbol` `engine` and `portfolio` track (multi-symbol backtests are
/// out of scope for v1). `exit_spec` supplies the four fields `fills::resolve_exit`
/// needs to recompute fill-time stop/trailing/take-profit levels — see this plan's
/// design note on why `run` takes `&Exit` rather than a full spec.
pub fn run(
    engine: &mut StrategyEngine,
    exit_spec: &Exit,
    symbol: &str,
    bars: &[spec_engine::Bar],
    starting_capital: Decimal,
    config: &FillConfig,
) -> BacktestOutput {
    let mut portfolio = Portfolio::new(starting_capital);
    let mut equity_curve = Vec::with_capacity(bars.len());
    let mut trades = Vec::new();
    let mut queued: Vec<Queued> = Vec::new();
    let mut halted: Option<HaltReason> = None;
    // The ATR legs the open position's entry resolved to (D2), so its stop,
    // target and trailing fills price where the interpreter evaluated them.
    // Empty for a spec without `exit.atr`. Single-symbol, so one slot.
    let mut position_override = ExitOverride::default();

    for bar in bars {
        // Friction is per bar, not per run: an extended-session spec pays the
        // wider pre-market/after-hours figure on those bars and the ordinary
        // one during regular hours. For every other spec this returns `*config`
        // unchanged.
        let config = &config.for_bar(bar.ts_ns);
        // A bar in which nothing traded cannot fill anything. Refusing the
        // fill is the one piece of fill realism the available data actually
        // supports: it does not model book depth or a queue, it just refuses
        // to invent a counterparty where the tape shows none. What is queued
        // stays queued for the next traded bar.
        //
        // The INTERPRETER still sees the bar, exactly as live (#104): the
        // runtime calls `on_bar` on every bar, traded or not, so skipping one
        // here computed SMAs, z-scores and `bars_held` over a different series.
        // Its new intents join the queue rather than replace it -- live submits
        // every intent the moment it is decided, and an unfilled order is not
        // withdrawn because another decision followed it.
        //
        // What is still queued is what live would list as this strategy's open
        // orders, so the interpreter is told about it exactly as bot-runtime
        // tells it about the broker's (#154): an entry still unfilled is an
        // entry in flight, not a position closed elsewhere, and is not entered
        // again.
        if bar.volume.is_zero() {
            let equity_now = portfolio.equity(symbol, bar.close);
            portfolio.mark_day_and_peak(bar.ts_ns, equity_now);
            portfolio.update_trailing_high(symbol, bar.close);
            if halted.is_none() {
                let working = working_orders(&queued);
                let intents = drive(
                    engine,
                    &portfolio,
                    &working,
                    symbol,
                    bar,
                    equity_now,
                    &mut halted,
                );
                queue_decisions(&mut queued, intents, engine.submission_ns(bar));
            }
            // The equity curve still gets its point — the position is marked
            // to this bar's close even though nothing could trade — so an
            // untraded bar shows as a flat step, not a hole.
            equity_curve.push(EquityPoint {
                ts_ns: bar.ts_ns,
                equity: equity_now,
            });
            continue;
        }
        // 1. Resolve intents queued from the previous bar at THIS bar's
        //    prices — no look-ahead: an intent decided on the prior bar's
        //    close fills no earlier than this bar.
        for Queued { intent, .. } in queued.drain(..) {
            let fill = match intent {
                Intent::Enter {
                    side,
                    target_fraction,
                    exit_override,
                    ..
                } => {
                    position_override = exit_override;
                    let equity_for_sizing = portfolio.equity(symbol, bar.open);
                    fills::resolve_enter(
                        symbol,
                        side,
                        target_fraction,
                        equity_for_sizing,
                        portfolio.cash,
                        bar,
                        config,
                    )
                }
                Intent::Buy { notional, .. } => {
                    fills::resolve_buy(symbol, notional, portfolio.cash, bar, config)
                }
                Intent::Exit { reason, .. } => match portfolio.position(symbol) {
                    // `None` from `resolve_exit` is a real outcome, not an
                    // error: out of hours a broker-held leg cannot trigger, so
                    // the position STAYS OPEN at its true exposure and the
                    // interpreter re-decides on the next bar — which is exactly
                    // what the broker does (`fills::defers_to_the_regular_session`).
                    Some(position) => {
                        match fills::resolve_exit_with(
                            symbol,
                            reason,
                            position,
                            exit_spec,
                            &position_override,
                            bar,
                            config,
                        ) {
                            Some(fill) => fill,
                            None => continue,
                        }
                    }
                    None => continue, // nothing open to exit; defensive, should not happen
                },
                // A halt flattens with `Signal`, which the live loop submits
                // itself and which therefore DOES execute out of hours. It is
                // never deferred, so this cannot silently leave a halted
                // strategy holding a position.
                Intent::Halt { .. } => match portfolio.position(symbol) {
                    Some(position) => match fills::resolve_exit(
                        symbol,
                        ExitReason::Signal,
                        position,
                        exit_spec,
                        bar,
                        config,
                    ) {
                        Some(fill) => fill,
                        None => continue,
                    },
                    None => continue,
                },
                // Never queued: `queue_decisions` applies a cancel the moment
                // it is decided.
                Intent::CancelEntry { .. } => continue,
            };
            if let Some(trade) = portfolio.apply_fill(&fill) {
                trades.push(trade);
            }
        }

        // 2. Mark-to-market at this bar's close; this equity value also
        //    seeds `ctx.equity` below.
        let equity_now = portfolio.equity(symbol, bar.close);
        portfolio.mark_day_and_peak(bar.ts_ns, equity_now);
        portfolio.update_trailing_high(symbol, bar.close);

        // 3. Drive the interpreter — unless already halted, in which case
        //    no further bars are evaluated (the flatten already
        //    queued/applied; the loop continues only to keep recording the
        //    equity curve through the end of the data).
        //    Everything queued was resolved above, so nothing is working.
        if halted.is_none() {
            let decided = drive(
                engine,
                &portfolio,
                &[],
                symbol,
                bar,
                equity_now,
                &mut halted,
            );
            queue_decisions(&mut queued, decided, engine.submission_ns(bar));
        }

        equity_curve.push(EquityPoint {
            ts_ns: bar.ts_ns,
            equity: equity_now,
        });
    }

    let open_position = portfolio.position(symbol).cloned();
    BacktestOutput {
        equity_curve,
        trades,
        open_position,
        halted,
    }
}

/// An intent decided but not yet resolved, with the bar-clock instant it was
/// submitted ([`StrategyEngine::submission_ns`] of its deciding bar) -- the
/// backtest's stand-in for the broker's `submitted_at` (#154).
#[derive(Debug, Clone, PartialEq)]
pub struct Queued {
    pub intent: Intent,
    pub submitted_ns: i64,
}

/// Intents decided but not yet filled, as the broker would list them: this
/// strategy's open orders (#154). An `Enter` rests on its entry side and a
/// `Buy` on the buy side. A queued `Exit`/`Halt` is left out: it trades the
/// reducing side, which the interpreter never reads as an entry in flight, so
/// listing it could change no decision.
pub fn working_orders(queued: &[Queued]) -> Vec<WorkingOrder> {
    queued
        .iter()
        .filter_map(|q| match &q.intent {
            Intent::Enter { symbol, side, .. } => Some(WorkingOrder {
                symbol: symbol.clone(),
                side: side.entry_order_side(),
                submitted_ns: q.submitted_ns,
            }),
            Intent::Buy { symbol, .. } => Some(WorkingOrder {
                symbol: symbol.clone(),
                side: OrderSide::Buy,
                submitted_ns: q.submitted_ns,
            }),
            Intent::Exit { .. } | Intent::Halt { .. } | Intent::CancelEntry { .. } => None,
        })
        .collect()
}

/// Queue what the interpreter just decided for resolution at the next traded
/// bar. A `CancelEntry` is not queued: it withdraws the still-queued entry on
/// that symbol's entry side NOW, as a live cancel takes effect at the broker
/// before the next bar -- otherwise the abandoned entry would fill at the very
/// next traded bar (#154).
fn queue_decisions(queued: &mut Vec<Queued>, decided: Vec<Intent>, submitted_ns: i64) {
    for intent in decided {
        match intent {
            Intent::CancelEntry { symbol, side } => queued.retain(|q| {
                !matches!(&q.intent, Intent::Enter { symbol: s, side: d, .. } if *s == symbol && *d == side)
            }),
            other => queued.push(Queued {
                intent: other,
                submitted_ns,
            }),
        }
    }
}

/// Hand `bar` to the interpreter with the portfolio and the still-working
/// orders as its context and return the intents it decides, recording a
/// `Halt` in `halted`.
fn drive(
    engine: &mut StrategyEngine,
    portfolio: &Portfolio,
    working: &[WorkingOrder],
    symbol: &str,
    bar: &spec_engine::Bar,
    equity_now: Decimal,
    halted: &mut Option<HaltReason>,
) -> Vec<Intent> {
    let ctx_position = portfolio.position(symbol).map(|p| Position {
        symbol: symbol.to_string(),
        qty: p.qty,
        avg_price: p.avg_price,
    });
    let ctx_positions: Vec<Position> = ctx_position.into_iter().collect();
    let ctx = EvalCtx {
        positions: &ctx_positions,
        working_orders: Some(working),
        equity: equity_now,
        day_start_equity: portfolio.day_start_equity,
        peak_equity: portfolio.peak_equity,
        news: None,
        funding: None,
    };
    let intents = engine.on_bar(symbol, bar, &ctx);
    for intent in &intents {
        if let Intent::Halt { reason } = intent {
            *halted = Some(*reason);
        }
    }
    intents
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::spec::{
        DataFeed, Entry, EntryRule, Evaluate, OrderType, Risk, Schedule, Signal as SpecSignal,
        Sizing, SpecAssetClass, StrategySpec, Timeframe, Universe, UniverseStatic,
    };

    /// SmaCross(1,2), 5% stop, FixedFraction 25%, D1 — the same minimal
    /// shape used by spec-engine's own tests, built here against
    /// `contracts::spec` directly (spec-engine's private `sample_spec()`
    /// test helper isn't exported).
    fn sample_spec() -> StrategySpec {
        StrategySpec {
            spec_version: "0.1".to_string(),
            id: "engine-test".to_string(),
            name: None,
            notes: None,
            universe: Universe::Static(UniverseStatic {
                asset_class: SpecAssetClass::UsEquity,
                symbols: vec!["AAPL.US".to_string()],
            }),
            data: vec![DataFeed::Bars1m],
            signals: vec![SpecSignal::SmaCross {
                id: "fast_slow".to_string(),
                fast: 1,
                slow: 2,
            }],
            entry: Entry {
                rule: EntryRule::AllSignals,
                order_type: OrderType::Market,
                limit_offset_bps: None,
            },
            exit: Exit {
                stop_loss_pct: 5.0,
                take_profit_pct: None,
                trailing_stop_pct: None,
                time_stop_bars: None,
                atr: None,
            },
            sizing: Sizing::FixedFraction { position_pct: 25.0 },
            risk: Risk {
                max_positions: 5,
                max_gross_exposure: 1.0,
                daily_loss_kill_pct: 50.0,
                max_drawdown_kill_pct: 50.0,
                venue_deviation_max_bps: None,
            },
            schedule: Schedule {
                sessions: Default::default(),
                evaluate: Evaluate::OnBarClose,
                timeframe: Timeframe::D1,
            },
        }
    }

    fn flat_bar(ts_ns: i64, close: i64) -> spec_engine::Bar {
        let d = Decimal::from(close);
        spec_engine::Bar {
            open: d,
            high: d,
            low: d,
            close: d,
            // Non-zero: a zero-volume bar is now "nothing traded" and
            // fills nothing (backtester's volume gate).
            volume: Decimal::ONE,
            ts_ns,
        }
    }

    fn frictionless() -> FillConfig {
        FillConfig {
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
            extended_slippage_bps: None,
            bar_width_ns: 0,
        }
    }

    // 4 flat daily bars, closes 10,10,12,11.4: SmaCross(1,2) crosses above
    // on bar index 2 (close=12) -> Enter queued; resolves at bar index 3's
    // open (=11.4), opening a position; that same bar's close (11.4) also
    // hits the 5% stop off entry=12 (level=11.4) from the INTERPRETER's own
    // perspective -> Exit(StopLoss) decided but not yet resolved (no bar 4
    // exists) — proving both the entry-fill path and the
    // decided-but-unresolved-at-end-of-data path in one small fixture.
    #[test]
    fn enters_on_the_bar_after_a_cross_and_leaves_the_exit_decision_queued_at_end_of_data() {
        let spec = sample_spec();
        let mut engine =
            StrategyEngine::from_any(&contracts::spec::AnySpec::V1(spec.clone())).unwrap();
        let day_ns = 86_400_000_000_000i64;
        let bars = vec![
            flat_bar(0, 10),
            flat_bar(day_ns, 10),
            flat_bar(2 * day_ns, 12),
            flat_bar(3 * day_ns, 11 /* placeholder, overridden below */),
        ];
        let mut bars = bars;
        bars[3].open = Decimal::new(114, 1);
        bars[3].high = Decimal::new(114, 1);
        bars[3].low = Decimal::new(114, 1);
        bars[3].close = Decimal::new(114, 1);

        let output = run(
            &mut engine,
            &spec.exit,
            "AAPL.US",
            &bars,
            Decimal::from(100_000),
            &frictionless(),
        );

        assert_eq!(output.trades, vec![]); // exit decided, not yet resolved
        assert_eq!(output.halted, None);
        let open = output.open_position.expect("entry should have filled");
        assert_eq!(open.avg_price, Decimal::new(114, 1));
        // 0.25*100_000/11.4 = 2192.98245614035087719298..., rounded (not
        // truncated) to QTY_SCALE=8 dp per fills::resolve_enter's fractional
        // sizing (Task 4: crypto sizes must stay fractional, never truncate
        // to whole units).
        assert_eq!(open.qty, Decimal::new(219298245614, 8));
        assert_eq!(output.equity_curve.len(), 4);
        // bars 0-2: flat cash, no position yet.
        for point in &output.equity_curve[0..3] {
            assert_eq!(point.equity, Decimal::from(100_000));
        }
        // bar 3: entry filled at 11.4, marked at the same flat close -> unchanged.
        assert_eq!(output.equity_curve[3].equity, Decimal::from(100_000));
    }

    fn ohlc(ts_ns: i64, o: Decimal, h: Decimal, l: Decimal, c: Decimal) -> spec_engine::Bar {
        spec_engine::Bar {
            open: o,
            high: h,
            low: l,
            close: c,
            volume: Decimal::ONE,
            ts_ns,
        }
    }

    /// D2, end to end: an ATR spec's stop fills where the interpreter put it.
    ///
    /// Eight bars at 10 with a range of 2, then a 12 (true range 3) that fires
    /// the cross: ATR(2) = 2.5, so the 0.125x stop is 0.125 x 2.5 / 12 =
    /// 2.6041..% of the decision close, a level of 11.6875 — where the spec's
    /// own 5% would be 11.4. The entry fills at 12 and closes 12.2; a close of 11.5 decides
    /// the stop (it outranks the signal exit the fall also fires); the next bar trades through it and fills AT 11.6875.
    #[test]
    fn an_atr_stop_fills_at_the_level_its_entry_resolved() {
        let mut spec = sample_spec();
        spec.exit.atr = Some(contracts::spec::AtrExit {
            period: 2,
            stop_loss_mult: Some(0.125),
            take_profit_mult: None,
            trailing_stop_mult: None,
        });
        let mut engine =
            StrategyEngine::from_any(&contracts::spec::AnySpec::V1(spec.clone())).unwrap();
        let day = 86_400_000_000_000i64;
        let d = |units: i64, scale: u32| Decimal::new(units, scale);
        let mut bars: Vec<_> = (0..8)
            .map(|i| ohlc(i * day, d(10, 0), d(11, 0), d(9, 0), d(10, 0)))
            .collect();
        bars.push(ohlc(8 * day, d(12, 0), d(13, 0), d(11, 0), d(12, 0)));
        // Still rising, so SmaCross(1,2) does not signal an exit here.
        bars.push(ohlc(9 * day, d(12, 0), d(125, 1), d(115, 1), d(122, 1)));
        bars.push(ohlc(10 * day, d(119, 1), d(12, 0), d(11, 0), d(115, 1)));
        bars.push(ohlc(11 * day, d(118, 1), d(119, 1), d(11, 0), d(112, 1)));

        let output = run(
            &mut engine,
            &spec.exit,
            "AAPL.US",
            &bars,
            Decimal::from(100_000),
            &frictionless(),
        );

        let [trade] = output.trades.as_slice() else {
            panic!("expected one trade, got {:?}", output.trades);
        };
        assert_eq!(trade.reason, ExitReason::StopLoss);
        assert_eq!(trade.entry_price, d(12, 0));
        assert_eq!(trade.exit_price, d(116875, 4));
    }

    fn untraded(mut bar: spec_engine::Bar) -> spec_engine::Bar {
        bar.volume = Decimal::ZERO;
        bar
    }

    /// #104: the live runtime hands EVERY bar to the interpreter, traded or
    /// not, so a zero-volume bar's close must move the signals here too.
    /// Closes 10,10,12,11.4 with the 12 untraded: the cross is decided ON the
    /// untraded bar and fills at the next traded bar's open (11.4). Skipping
    /// the bar instead showed the interpreter 10,10,11.4 -- a later cross,
    /// an unfilled decision, and no position.
    #[test]
    fn an_untraded_bar_still_moves_the_signals() {
        let spec = sample_spec();
        let mut engine =
            StrategyEngine::from_any(&contracts::spec::AnySpec::V1(spec.clone())).unwrap();
        let day_ns = 86_400_000_000_000i64;
        let mut last = flat_bar(3 * day_ns, 11);
        last.open = Decimal::new(114, 1);
        last.high = Decimal::new(114, 1);
        last.low = Decimal::new(114, 1);
        last.close = Decimal::new(114, 1);
        let bars = vec![
            flat_bar(0, 10),
            flat_bar(day_ns, 10),
            untraded(flat_bar(2 * day_ns, 12)),
            last,
        ];

        let output = run(
            &mut engine,
            &spec.exit,
            "AAPL.US",
            &bars,
            Decimal::from(100_000),
            &frictionless(),
        );

        let open = output
            .open_position
            .expect("the cross on the untraded bar should fill at the next traded bar");
        assert_eq!(open.avg_price, Decimal::new(114, 1));
        assert_eq!(output.equity_curve.len(), 4);
    }

    /// An untraded bar still cannot fill anything: a decision queued before
    /// it waits for the next traded bar. The interpreter sees the untraded
    /// bars too; an edge-triggered signal (a cross) does not fire again on
    /// them, so the entry fills once.
    #[test]
    fn a_decision_waits_through_an_untraded_bar_and_fills_once() {
        let spec = sample_spec();
        let mut engine =
            StrategyEngine::from_any(&contracts::spec::AnySpec::V1(spec.clone())).unwrap();
        let day_ns = 86_400_000_000_000i64;
        let bars = vec![
            flat_bar(0, 10),
            flat_bar(day_ns, 10),
            flat_bar(2 * day_ns, 12), // cross -> Enter queued
            untraded(flat_bar(3 * day_ns, 14)),
            untraded(flat_bar(4 * day_ns, 15)),
            flat_bar(5 * day_ns, 13), // first traded bar -> the one fill
        ];

        let output = run(
            &mut engine,
            &spec.exit,
            "AAPL.US",
            &bars,
            Decimal::from(100_000),
            &frictionless(),
        );

        let open = output.open_position.expect("the queued entry fills");
        assert_eq!(open.avg_price, Decimal::from(13));
        // One 25% entry at 13, not two.
        assert_eq!(open.qty, Decimal::new(192307692308, 8));
        assert_eq!(output.trades, vec![]);
    }

    /// The queue reads as the broker's open orders would: an entry on its
    /// entry side (a short opens with a sell), a DCA buy as a buy, and nothing
    /// for exits, which trade the reducing side.
    #[test]
    fn queued_intents_read_as_working_orders_on_the_side_they_trade() {
        let queued: Vec<Queued> = vec![
            Intent::Enter {
                symbol: "AAPL.US".into(),
                side: spec_engine::Side::Short,
                target_fraction: Decimal::new(25, 2),
                exit_override: Default::default(),
            },
            Intent::Buy {
                symbol: "BTC-USD.X".into(),
                notional: Decimal::from(100),
            },
            Intent::Exit {
                symbol: "MSFT.US".into(),
                reason: ExitReason::Signal,
            },
        ]
        .into_iter()
        .enumerate()
        .map(|(i, intent)| Queued {
            intent,
            submitted_ns: 100 + i as i64,
        })
        .collect();
        assert_eq!(
            working_orders(&queued),
            vec![
                WorkingOrder {
                    symbol: "AAPL.US".into(),
                    side: OrderSide::Sell,
                    submitted_ns: 100,
                },
                WorkingOrder {
                    symbol: "BTC-USD.X".into(),
                    side: OrderSide::Buy,
                    submitted_ns: 101,
                },
            ]
        );
    }

    /// #154, fixed in the interpreter and therefore in both paths. A
    /// level-triggered RSI entry decided on a traded bar is still unfilled at
    /// the next, untraded, bar. The queue tells the interpreter that entry is
    /// still working -- as the broker's open orders tell it live -- so it does
    /// not enter again, and exactly one entry fills at the next traded bar.
    /// (This test used to pin the double entry: the backtest matched live's
    /// defect rather than hiding it.)
    #[test]
    fn an_unfilled_entry_is_not_entered_again_on_a_level_signal_154() {
        let mut spec = sample_spec();
        spec.signals = vec![SpecSignal::RsiThreshold {
            id: "rsi".to_string(),
            period: 2,
            enter_below: 30.0,
            exit_above: None,
        }];
        let mut engine =
            StrategyEngine::from_any(&contracts::spec::AnySpec::V1(spec.clone())).unwrap();
        let day_ns = 86_400_000_000_000i64;
        let bars = vec![
            flat_bar(0, 20),
            flat_bar(day_ns, 19),
            flat_bar(2 * day_ns, 18),           // RSI 0 -> Enter queued
            untraded(flat_bar(3 * day_ns, 17)), // unfilled; RSI 0, but the entry is working
            flat_bar(4 * day_ns, 16),           // the one entry fills here
            flat_bar(5 * day_ns, 20),           // marks what is held
        ];

        let output = run(
            &mut engine,
            &spec.exit,
            "AAPL.US",
            &bars,
            Decimal::from(100_000),
            &frictionless(),
        );

        // ONE 25% entry of 1562.5 at 16. Its stop is priced off the 18 it was
        // decided at -- as the broker-held leg is live -- so the fill bar's 16
        // closes it at the next open, 20: 75_000 + 1562.5 x 20 = 106_250. The
        // double entry held 3125 and read 112_500.
        assert_eq!(
            output.trades.len(),
            1,
            "exactly one entry: {:?}",
            output.trades
        );
        assert_eq!(output.trades[0].qty, Decimal::new(15625, 1));
        assert_eq!(output.trades[0].entry_price, Decimal::from(16));
        assert_eq!(
            output.equity_curve.last().unwrap().equity,
            Decimal::from(106_250)
        );
    }

    /// #154 review: a stale entry is abandoned after
    /// `spec_engine::MAX_ENTRY_REST_BARS` untraded bars, exactly as live
    /// cancels a GTC entry that never fills. The queued entry is withdrawn and
    /// never fills at the next traded bar; one bar of grace follows, then the
    /// still-true signal enters afresh and that entry fills.
    #[test]
    fn a_stale_queued_entry_is_abandoned_after_the_bound_154() {
        assert_eq!(
            spec_engine::MAX_ENTRY_REST_BARS,
            5,
            "this fixture counts 5 bars"
        );
        let mut spec = sample_spec();
        spec.signals = vec![SpecSignal::RsiThreshold {
            id: "rsi".to_string(),
            period: 2,
            enter_below: 30.0,
            exit_above: None,
        }];
        let mut engine =
            StrategyEngine::from_any(&contracts::spec::AnySpec::V1(spec.clone())).unwrap();
        let day_ns = 86_400_000_000_000i64;
        let mut bars = vec![
            flat_bar(0, 20),
            flat_bar(day_ns, 19),
            flat_bar(2 * day_ns, 18), // Enter decided
        ];
        // Rests through 5 untraded bars; abandoned on the 5th (index 7).
        for (i, close) in [17, 16, 15, 14, 13].into_iter().enumerate() {
            bars.push(untraded(flat_bar((3 + i as i64) * day_ns, close)));
        }
        bars.push(flat_bar(8 * day_ns, 12)); // traded: nothing to fill; grace
        bars.push(flat_bar(9 * day_ns, 11)); // Enter again
        bars.push(flat_bar(10 * day_ns, 11)); // the new entry fills at 11
        bars.push(flat_bar(11 * day_ns, 11));

        let output = run(
            &mut engine,
            &spec.exit,
            "AAPL.US",
            &bars,
            Decimal::from(100_000),
            &frictionless(),
        );

        let open = output.open_position.expect("the fresh entry fills");
        assert_eq!(
            open.entry_ts_ns, bars[10].ts_ns,
            "not the abandoned one at bar 8"
        );
        assert_eq!(open.avg_price, Decimal::from(11));
        assert_eq!(output.trades, vec![]);
    }
}
