//! THE slice-L keystone: bot-runtime's `driver::on_closed_bar`, fed the same
//! bar fixture and spec as `spec_engine::interpreter`'s own
//! `golden_intent_sequence_over_a_fixed_bar_fixture` golden, must translate
//! the identical intent sequence into the identical `OrderAction` sequence.
//! Proves "one interpreter" (principle #8) end-to-end through the live
//! driver's own ctx-building/translation code, not just the bare
//! `StrategyEngine::on_bar` call spec-engine's own test already covers.

use std::cell::RefCell;

use rust_decimal::Decimal;

use bot_runtime::core_api_client::{CoreApiClient, CoreApiError, EquitySnapshot};
use bot_runtime::driver::on_closed_bar;
use bot_runtime::registry_client::RegistryClient;
use bot_runtime::sink::{OrderAction, OrderSink, Protection};
use bot_runtime::state::PeakTracker;

/// A `RegistryClient` that is never called.
///
/// This test drives the FILE-mode shape, where no version was booted and so
/// there is nothing a handover could be measured between — `on_closed_bar` is
/// passed `None`, and this type exists only to name the generic parameter.
/// Every method panics rather than returning a default, so a future change that
/// silently starts reporting here fails loudly instead of quietly adding a
/// handover to a mode that has no versions.
struct NoRegistry;

impl RegistryClient for NoRegistry {
    async fn active_version(&self, _id: &str) -> Result<Option<i32>, CoreApiError> {
        panic!("file mode must never poll the registry")
    }
    async fn spec_at(&self, _id: &str, _v: i32) -> Result<Option<String>, CoreApiError> {
        panic!("file mode must never fetch a registry spec")
    }
    async fn report_running_version(
        &self,
        _id: &str,
        _version: i32,
        _ts_ns: i64,
        _marks: &[(String, Decimal, Decimal)],
    ) -> Result<(), CoreApiError> {
        panic!("file mode booted no version, so it must never report one")
    }

    async fn heartbeat(
        &self,
        _id: &str,
        _running_version: Option<i32>,
        _ts_ns: i64,
    ) -> Result<(), CoreApiError> {
        Ok(())
    }

    async fn risk_state(
        &self,
        _id: &str,
        _version: i32,
    ) -> Result<bot_runtime::registry_client::RiskState, CoreApiError> {
        panic!("file mode booted no version, so it has no kill-switch state to read")
    }

    async fn record_peak(
        &self,
        _id: &str,
        _version: i32,
        _peak: Decimal,
    ) -> Result<(), CoreApiError> {
        panic!("file mode booted no version, so it must never report a peak")
    }

    async fn record_halt(
        &self,
        _id: &str,
        _version: i32,
        _ts_ns: i64,
        _reason: &str,
    ) -> Result<(), CoreApiError> {
        panic!("file mode booted no version, so it must never report a halt")
    }
}

use contracts::spec::{
    AnySpec, DataFeed, Entry, EntryRule, Evaluate, Exit, OrderType, Risk, Schedule,
    Signal as SpecSignal, Sizing, SpecAssetClass, StrategySpec, Timeframe, Universe,
    UniverseStatic,
};
use spec_engine::{Bar, Position, Side, StrategyEngine};

const SYMBOL: &str = "AAPL.US";

fn sample_spec() -> StrategySpec {
    StrategySpec {
        spec_version: "0.1".to_string(),
        id: "parity-test".to_string(),
        name: None,
        notes: None,
        universe: Universe::Static(UniverseStatic {
            asset_class: SpecAssetClass::UsEquity,
            symbols: vec![SYMBOL.to_string()],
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

fn bar(close: i64, ts_ns: i64) -> Bar {
    let d = Decimal::from(close);
    Bar {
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

/// A fake broker holding a shadow position book, kept in sync EXACTLY the
/// way `crates/spec-engine/src/interpreter.rs`'s own `apply_intents` test
/// helper does: `Enter` -> one unit at the bar's close; `Exit` -> removed.
/// Equity/last_equity are held constant (this test proves intent-sequence
/// and translation correctness, not PnL accounting — that is separately,
/// exhaustively covered by `tools/backtester`'s own golden tests).
struct FakeCoreApiClient {
    positions: RefCell<Vec<Position>>,
}

impl FakeCoreApiClient {
    fn new() -> Self {
        Self {
            positions: RefCell::new(Vec::new()),
        }
    }

    fn apply(&self, action: &OrderAction, last_close: Decimal) {
        let mut positions = self.positions.borrow_mut();
        match action {
            OrderAction::Enter { symbol, .. } => positions.push(Position {
                symbol: symbol.clone(),
                qty: Decimal::ONE,
                avg_price: last_close,
            }),
            // Either protection shape closes the position; only the ORDER of
            // the two broker calls differs, and this fake has no broker.
            OrderAction::Exit { symbol, .. } => positions.retain(|p| &p.symbol != symbol),
            OrderAction::Buy { .. }
            | OrderAction::Halt { .. }
            | OrderAction::CancelEntry { .. } => {}
        }
    }
}

impl CoreApiClient for FakeCoreApiClient {
    async fn get_working_orders(
        &self,
        _strategy_id: &str,
    ) -> Result<Vec<bot_runtime::core_api_client::OwnWorkingOrder>, CoreApiError> {
        Ok(Vec::new())
    }
    async fn cancel_working_order(
        &self,
        _strategy_id: &str,
        _client_order_id: &str,
    ) -> Result<(), CoreApiError> {
        Ok(())
    }
    async fn submit_order(&self, _order: &serde_json::Value) -> Result<(), CoreApiError> {
        Ok(())
    }
    async fn close_position(
        &self,
        _instrument_id: &str,
        _cancel_resting: bool,
    ) -> Result<(), CoreApiError> {
        Ok(())
    }
    async fn cancel_orders(&self, _instrument_id: &str) -> Result<(), CoreApiError> {
        Ok(())
    }
    async fn get_positions(&self) -> Result<Vec<Position>, CoreApiError> {
        Ok(self.positions.borrow().clone())
    }
    async fn get_equity(&self) -> Result<EquitySnapshot, CoreApiError> {
        Ok(EquitySnapshot {
            equity: Decimal::from(100_000),
            last_equity: Decimal::from(100_000),
        })
    }
}

/// Wraps a `RecordingSink` and additionally applies each action to the fake
/// broker's shadow book, so the NEXT bar's `get_positions()` reflects it —
/// mirrors the backtester's "resolve fills before building next ctx" ordering.
struct TrackingSink<'a> {
    fake: &'a FakeCoreApiClient,
    last_close: Decimal,
    pub actions: Vec<OrderAction>,
}

impl<'a> OrderSink for TrackingSink<'a> {
    async fn submit(&mut self, action: OrderAction) {
        self.fake.apply(&action, self.last_close);
        self.actions.push(action);
    }

    // File mode: nothing attributed, so the driver reads no working orders
    // and every entry here fills before the next bar, as the golden assumes.
    fn strategy_id(&self) -> &str {
        ""
    }
}

/// The SEAM, pinned at the call site: the shape of an entry follows the instant
/// it will be SUBMITTED, and `on_closed_bar` really does forward that instant to
/// `entry_protection`.
///
/// Same equity fixture and the same regular-session bars as the golden above —
/// only the submit clock moves, to 18:00 ET. The golden gets `Attached`; this
/// gets `PostFill`, because Alpaca refuses a bracket with `extended_hours` and
/// out there that shape does not exist.
///
/// Worth its own test because the bug was not in `entry_protection` (which was
/// always right about the instant it was handed) but in WHICH instant the
/// driver handed it: the bar's label rather than the wall clock, putting the
/// bot on a different session from core-api's routing whenever evaluation
/// straddled a boundary.
#[tokio::test]
async fn an_entry_submitted_out_of_hours_takes_the_post_fill_shape() {
    let spec = sample_spec();
    let mut engine = StrategyEngine::from_any(&AnySpec::V1(spec)).unwrap();
    let fake = FakeCoreApiClient::new();
    let mut peak = PeakTracker::new();
    let mut halted = false;
    let rth_base_ns = 1_786_973_400_000_000_000i64;
    let hour_ns = 3_600_000_000_000i64;
    // 2026-08-17 18:00 ET — after-hours, and deliberately NOT derived from the
    // bars, which stay in the regular session exactly as the golden's do.
    let after_hours_ns = 1_787_004_000_000_000_000i64;

    let all_symbols = vec![SYMBOL.to_string()];
    let mut entries: Vec<OrderAction> = Vec::new();
    for (i, &c) in [10i64, 10, 12].iter().enumerate() {
        let b = bar(c, rth_base_ns + hour_ns * i as i64);
        let mut sink = TrackingSink {
            fake: &fake,
            last_close: b.close,
            actions: Vec::new(),
        };
        on_closed_bar(
            &mut engine,
            &fake,
            &mut sink,
            &mut peak,
            SYMBOL,
            &all_symbols,
            &b,
            Some(Decimal::from(5)),
            None,
            Protection::Attached,
            after_hours_ns,
            &mut halted,
            None::<(&mut bot_runtime::driver::FirstBarReport, &NoRegistry)>,
        )
        .await;
        entries.extend(sink.actions);
    }

    let entry = entries.first().expect("the third bar enters");
    match entry {
        OrderAction::Enter {
            protection, qty, ..
        } => {
            assert_eq!(*protection, Protection::PostFill);
            // SIZING still keys on the BOOT shape, which is an asset-class
            // rule: whole shares, because Alpaca supports fractional equity
            // only as a market order and a fractional position could carry no
            // stop at all. Reading the per-bar shape here once sized this same
            // entry at 2083.33333333 shares.
            assert_eq!(*qty, Decimal::from(2083));
        }
        other => panic!("expected an Enter, got {other:?}"),
    }
}

#[tokio::test]
async fn driver_reproduces_spec_engines_own_golden_intent_sequence() {
    let spec = sample_spec();
    let mut engine = StrategyEngine::from_any(&AnySpec::V1(spec)).unwrap();
    let fake = FakeCoreApiClient::new();
    let mut peak = PeakTracker::new();
    let mut halted = false;
    // 2026-08-17 (a Monday) 09:30 ET, stepping an hour per bar so all six sit
    // inside one regular session. They used to be `day_ns * i` from the epoch —
    // 1970, which is not a US trading session, and once `entry_protection`
    // started reading the bar's session that made this EQUITY fixture resolve
    // to the out-of-hours PostFill shape. The fixture's premise is a
    // regular-session bracket entry, so its timestamps now say so.
    let rth_base_ns = 1_786_973_400_000_000_000i64;
    let hour_ns = 3_600_000_000_000i64;

    let closes = [
        10i64, 10, 12, 11, /* placeholder, overridden below */
        13, 20,
    ];
    let mut bars: Vec<Bar> = closes
        .iter()
        .enumerate()
        .map(|(i, &c)| bar(c, rth_base_ns + hour_ns * i as i64))
        .collect();
    // bar index 3's close is 11.4 (the exact 5% stop level off entry@12),
    // matching spec-engine's own golden fixture precisely.
    bars[3].open = Decimal::new(114, 1);
    bars[3].high = Decimal::new(114, 1);
    bars[3].low = Decimal::new(114, 1);
    bars[3].close = Decimal::new(114, 1);

    let all_symbols = vec![SYMBOL.to_string()];
    let mut per_bar_actions: Vec<Vec<OrderAction>> = Vec::new();
    for b in &bars {
        let mut sink = TrackingSink {
            fake: &fake,
            last_close: b.close,
            actions: Vec::new(),
        };
        on_closed_bar(
            &mut engine,
            &fake,
            &mut sink,
            &mut peak,
            SYMBOL,
            &all_symbols,
            b,
            Some(Decimal::from(5)),
            None,
            // Equity fixture: an attached bracket, the shape this parity test
            // has always exercised.
            Protection::Attached,
            // Submitted a minute after the bar closed. An explicit instant, not
            // the wall clock, so this golden asserts the same shape whatever
            // time the suite runs -- and inside the regular session, which is
            // what makes `Attached` the right answer below.
            b.ts_ns + 60 * 1_000_000_000,
            &mut halted,
            // File-mode shape: no booted version, so nothing to report.
            None::<(&mut bot_runtime::driver::FirstBarReport, &NoRegistry)>,
        )
        .await;
        per_bar_actions.push(sink.actions);
    }

    // The exact per-bar shape spec-engine's own golden test proves for THIS
    // fixture: [], [], [Enter], [Exit(StopLoss)], [Enter], [].
    assert_eq!(per_bar_actions[0], vec![]);
    assert_eq!(per_bar_actions[1], vec![]);
    assert_eq!(
        per_bar_actions[2],
        vec![OrderAction::Enter {
            symbol: SYMBOL.to_string(),
            side: Side::Long,
            // WHOLE shares: floor(0.25 * 100_000 / 12) = floor(2083.33) = 2083.
            // A fractional order cannot carry the broker-held bracket
            // principle #6 requires, so entries size in shares, not dollars.
            qty: Decimal::from(2083),
            stop_price: Decimal::new(114, 1), // 12 * 0.95
            protection: Protection::Attached,
            take_profit_price: None,
        }]
    );
    assert_eq!(
        per_bar_actions[3],
        vec![OrderAction::Exit {
            symbol: SYMBOL.to_string(),
            protection: Protection::Attached,
        }]
    );
    assert_eq!(
        per_bar_actions[4],
        vec![OrderAction::Enter {
            symbol: SYMBOL.to_string(),
            side: Side::Long,
            qty: Decimal::from(1923),          // floor(25_000 / 13)
            stop_price: Decimal::new(1235, 2), // 13 * 0.95
            protection: Protection::Attached,
            take_profit_price: None,
        }]
    );
    assert_eq!(per_bar_actions[5], vec![]);
    assert!(!halted);
}

#[tokio::test]
async fn a_read_failure_skips_the_bar_instead_of_deciding_on_stale_truth() {
    struct FailingClient;
    impl CoreApiClient for FailingClient {
        async fn get_working_orders(
            &self,
            _strategy_id: &str,
        ) -> Result<Vec<bot_runtime::core_api_client::OwnWorkingOrder>, CoreApiError> {
            Ok(Vec::new())
        }
        async fn cancel_working_order(
            &self,
            _strategy_id: &str,
            _client_order_id: &str,
        ) -> Result<(), CoreApiError> {
            Ok(())
        }
        async fn submit_order(&self, _: &serde_json::Value) -> Result<(), CoreApiError> {
            Ok(())
        }
        async fn close_position(&self, _: &str, _cancel_resting: bool) -> Result<(), CoreApiError> {
            Ok(())
        }
        async fn cancel_orders(&self, _instrument_id: &str) -> Result<(), CoreApiError> {
            Ok(())
        }
        async fn get_positions(&self) -> Result<Vec<Position>, CoreApiError> {
            Err(CoreApiError::Status(502, "down".to_string()))
        }
        async fn get_equity(&self) -> Result<EquitySnapshot, CoreApiError> {
            Ok(EquitySnapshot {
                equity: Decimal::from(100_000),
                last_equity: Decimal::from(100_000),
            })
        }
    }

    let spec = sample_spec();
    let mut engine = StrategyEngine::from_any(&AnySpec::V1(spec)).unwrap();
    let client = FailingClient;
    let mut sink = bot_runtime::sink::RecordingSink::default();
    let mut peak = PeakTracker::new();
    let mut halted = false;
    let all_symbols = vec![SYMBOL.to_string()];

    on_closed_bar(
        &mut engine,
        &client,
        &mut sink,
        &mut peak,
        SYMBOL,
        &all_symbols,
        // A regular-session instant: this fixture is an equity bracket entry.
        &bar(12, 1_786_973_400_000_000_000),
        Some(Decimal::from(5)),
        None,
        Protection::Attached,
        1_786_973_460_000_000_000,
        &mut halted,
        None::<(&mut bot_runtime::driver::FirstBarReport, &NoRegistry)>,
    )
    .await;

    assert!(
        sink.actions.is_empty(),
        "a positions-read failure must skip the bar, not trade blind"
    );
    assert!(!halted);
}

/// A broker scripted bar by bar: what `get_working_orders` and `get_positions`
/// report when bar `i` closes. The live driver cannot tell it from core-api.
struct ScriptedBroker {
    bar: std::cell::Cell<usize>,
    working: Vec<Vec<bot_runtime::core_api_client::OwnWorkingOrder>>,
    positions: Vec<Vec<Position>>,
}

impl CoreApiClient for ScriptedBroker {
    async fn get_working_orders(
        &self,
        _strategy_id: &str,
    ) -> Result<Vec<bot_runtime::core_api_client::OwnWorkingOrder>, CoreApiError> {
        Ok(self.working[self.bar.get()].clone())
    }
    async fn cancel_working_order(
        &self,
        _strategy_id: &str,
        _client_order_id: &str,
    ) -> Result<(), CoreApiError> {
        Ok(())
    }
    async fn submit_order(&self, _order: &serde_json::Value) -> Result<(), CoreApiError> {
        Ok(())
    }
    async fn close_position(
        &self,
        _instrument_id: &str,
        _cancel_resting: bool,
    ) -> Result<(), CoreApiError> {
        Ok(())
    }
    async fn cancel_orders(&self, _instrument_id: &str) -> Result<(), CoreApiError> {
        Ok(())
    }
    async fn get_positions(&self) -> Result<Vec<Position>, CoreApiError> {
        Ok(self.positions[self.bar.get()].clone())
    }
    async fn get_equity(&self) -> Result<EquitySnapshot, CoreApiError> {
        Ok(EquitySnapshot {
            equity: Decimal::from(100_000),
            last_equity: Decimal::from(100_000),
        })
    }
}

const HOUR_NS: i64 = 3_600_000_000_000;

/// Hourly bars, so an hourly timeframe: how long an entry has rested is
/// counted in the spec timeframe's bars.
fn rsi_parity_spec() -> StrategySpec {
    let mut spec = sample_spec();
    spec.schedule.timeframe = Timeframe::H1;
    spec.signals = vec![SpecSignal::RsiThreshold {
        id: "rsi".to_string(),
        period: 2,
        enter_below: 30.0,
        exit_above: None,
    }];
    spec
}

/// Regular-session hours, one bar an hour, so no session rule moves either
/// path (see the golden above).
fn hourly_bars(closes: &[i64]) -> Vec<Bar> {
    let rth_base_ns = 1_786_973_400_000_000_000i64;
    let hour_ns = 3_600_000_000_000i64;
    closes
        .iter()
        .enumerate()
        .map(|(i, &c)| bar(c, rth_base_ns + hour_ns * i as i64))
        .collect()
}

/// The broker's view of the entry decided on `decided`: submitted at that
/// bar's close, which is what the backtest stamps its queued entry with.
fn resting_entry(decided: &Bar) -> Vec<bot_runtime::core_api_client::OwnWorkingOrder> {
    vec![bot_runtime::core_api_client::OwnWorkingOrder {
        order: spec_engine::WorkingOrder {
            symbol: SYMBOL.to_string(),
            side: spec_engine::OrderSide::Buy,
            submitted_ns: decided.ts_ns + HOUR_NS,
        },
        client_order_id: "capy-parity-entry".to_string(),
    }]
}

/// Drive bot-runtime's own driver over `bars` against `broker`, returning each
/// decided action as `(bar index, kind)`.
async fn live_decisions(
    spec: &StrategySpec,
    bars: &[Bar],
    broker: &ScriptedBroker,
) -> Vec<(usize, &'static str)> {
    let mut engine = StrategyEngine::from_any(&AnySpec::V1(spec.clone())).unwrap();
    let mut peak = PeakTracker::new();
    let mut halted = false;
    let all_symbols = vec![SYMBOL.to_string()];
    let mut live = Vec::new();
    for (i, b) in bars.iter().enumerate() {
        broker.bar.set(i);
        let mut sink = bot_runtime::sink::RecordingSink {
            strategy_id: "parity-154".to_string(),
            ..Default::default()
        };
        on_closed_bar(
            &mut engine,
            broker,
            &mut sink,
            &mut peak,
            SYMBOL,
            &all_symbols,
            b,
            Some(Decimal::from(5)),
            None,
            Protection::Attached,
            b.ts_ns,
            &mut halted,
            None::<(&mut bot_runtime::driver::FirstBarReport, &NoRegistry)>,
        )
        .await;
        for action in sink.actions {
            let kind = match action {
                OrderAction::Enter { .. } => "enter",
                OrderAction::Exit { .. } => "exit",
                OrderAction::Buy { .. } => "buy",
                OrderAction::Halt { .. } => "halt",
                OrderAction::CancelEntry { .. } => "cancel_entry",
            };
            live.push((i, kind));
        }
    }
    live
}

fn backtest(spec: &StrategySpec, bars: &[Bar]) -> backtester::engine::BacktestOutput {
    let mut engine = StrategyEngine::from_any(&AnySpec::V1(spec.clone())).unwrap();
    backtester::engine::run(
        &mut engine,
        &spec.exit,
        SYMBOL,
        bars,
        Decimal::from(100_000),
        &backtester::fills::FillConfig {
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
            extended_slippage_bps: None,
            bar_width_ns: 0,
        },
    )
}

/// #154, determinism across both paths (principle 8) on a SLOW fill.
///
/// A level-triggered RSI entry is decided on bar 2 and does not fill on bar 3:
/// live, the broker still lists it as working; in the backtest, bar 3 is
/// untraded, so it is still queued. It fills on bar 4, whose close breaches
/// the stop priced off the decision close, and the exit fills on bar 5.
///
/// Both paths must decide exactly ONE entry (bar 2) and one stop exit (bar 4).
/// Before #154 each decided a second entry on bar 3 -- live against broker
/// positions, the backtest against its portfolio -- so they agreed, wrongly.
#[tokio::test]
async fn a_slow_fill_decides_the_same_single_entry_live_and_in_backtest_154() {
    let spec = rsi_parity_spec();
    let bars = hourly_bars(&[20, 19, 18, 17, 16, 20]);

    let filled = vec![Position {
        symbol: SYMBOL.to_string(),
        qty: Decimal::from(1562),
        avg_price: Decimal::from(16),
    }];
    let broker = ScriptedBroker {
        bar: std::cell::Cell::new(0),
        working: vec![
            vec![],
            vec![],
            vec![],
            resting_entry(&bars[2]),
            vec![],
            vec![],
        ],
        positions: vec![vec![], vec![], vec![], vec![], filled, vec![]],
    };
    let live = live_decisions(&spec, &bars, &broker).await;
    assert_eq!(live, vec![(2, "enter"), (4, "exit")], "live decisions");

    let mut backtest_bars = bars.clone();
    backtest_bars[3].volume = Decimal::ZERO;
    let output = backtest(&spec, &backtest_bars);
    // Decided on bar 2, filled at bar 4's open; stop decided on bar 4, filled
    // at bar 5's open -- the same two decisions, one bar before each fill.
    assert_eq!(output.trades.len(), 1, "{:?}", output.trades);
    let trade = &output.trades[0];
    assert_eq!(trade.entry_ts_ns, bars[4].ts_ns);
    assert_eq!(trade.exit_ts_ns, bars[5].ts_ns);
    assert_eq!(trade.reason, spec_engine::ExitReason::StopLoss);
    assert!(output.open_position.is_none());
}

/// #154 review, both paths: a GTC entry that never fills is abandoned after
/// `MAX_ENTRY_REST_BARS` bars, one bar of grace follows, and the still-true
/// signal enters afresh. Live, the broker keeps listing the entry until the
/// cancel; in the backtest those bars are untraded, so it stays queued.
///
/// Live decides enter (2), cancel (7), enter (9); the backtest never fills the
/// abandoned entry and fills the fresh one at bar 10's open -- the same
/// decisions, each filled one bar later.
#[tokio::test]
async fn a_stale_gtc_entry_is_abandoned_the_same_way_live_and_in_backtest_154() {
    assert_eq!(
        spec_engine::MAX_ENTRY_REST_BARS,
        5,
        "this fixture counts 5 bars"
    );
    let spec = rsi_parity_spec();
    let bars = hourly_bars(&[20, 19, 18, 17, 16, 15, 14, 13, 12, 11, 11, 11]);

    let mut working = vec![Vec::new(); bars.len()];
    for w in working.iter_mut().take(8).skip(3) {
        *w = resting_entry(&bars[2]);
    }
    // The fresh entry of bar 9 fills before bar 10, as the backtest fills it.
    let mut positions = vec![Vec::new(); bars.len()];
    for p in positions.iter_mut().skip(10) {
        *p = vec![Position {
            symbol: SYMBOL.to_string(),
            qty: Decimal::from(2272),
            avg_price: Decimal::from(11),
        }];
    }
    let broker = ScriptedBroker {
        bar: std::cell::Cell::new(0),
        working,
        positions,
    };
    let live = live_decisions(&spec, &bars, &broker).await;
    assert_eq!(
        live,
        vec![(2, "enter"), (7, "cancel_entry"), (9, "enter")],
        "live decisions"
    );

    let mut backtest_bars = bars.clone();
    for b in backtest_bars.iter_mut().take(8).skip(3) {
        b.volume = Decimal::ZERO;
    }
    let output = backtest(&spec, &backtest_bars);
    let open = output.open_position.expect("the fresh entry fills");
    assert_eq!(
        open.entry_ts_ns, bars[10].ts_ns,
        "never the abandoned entry"
    );
    assert_eq!(output.trades, vec![]);
}
