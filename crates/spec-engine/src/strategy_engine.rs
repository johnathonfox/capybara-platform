//! One dispatch point over every strategy `kind` spec-engine supports.
//! `bot-runtime`/backtester drive `StrategyEngine::on_bar` uniformly; neither needs
//! to know which concrete interpreter is underneath.

use contracts::spec::{AnySpec, Kind, SpecSide, StrategySpec, StrategySpecV2};

use crate::dca::DcaInterpreter;
use crate::{Bar, EngineError, EvalCtx, Intent, Interpreter, Side};

pub enum StrategyEngine {
    SignalBased(Interpreter),
    Dca(DcaInterpreter),
}

impl StrategyEngine {
    /// Build from a v0.2 spec, dispatching on `spec.kind`. For `SignalBased`,
    /// `body.side` (the only place a v0.2 spec's side lives) is resolved into
    /// `spec_engine::Side` and threaded into `Interpreter::new` — the v0.1
    /// `StrategySpec` adapter built here carries no `side` field itself.
    pub fn build(spec: &StrategySpecV2) -> Result<Self, EngineError> {
        match &spec.kind {
            Kind::SignalBased(body) => {
                let adapter = StrategySpec {
                    spec_version: spec.spec_version.clone(),
                    id: spec.id.clone(),
                    name: spec.name.clone(),
                    notes: spec.notes.clone(),
                    universe: body.universe.clone(),
                    data: body.data.clone(),
                    signals: body.signals.clone(),
                    entry: body.entry.clone(),
                    exit: body.exit.clone(),
                    sizing: body.sizing.clone(),
                    risk: body.risk.clone(),
                    schedule: body.schedule.clone(),
                };
                let side = match body.side {
                    SpecSide::Long => Side::Long,
                    SpecSide::Short => Side::Short,
                };
                Ok(StrategyEngine::SignalBased(Interpreter::new(
                    &adapter, side,
                )?))
            }
            Kind::Dca(dca_spec) => Ok(StrategyEngine::Dca(DcaInterpreter::new(dca_spec)?)),
        }
    }

    /// Build from either spec version — a v0.1 spec always maps to
    /// `SignalBased` with `Side::Long` (v0.1 specs have no `side` field and
    /// predate short support entirely).
    pub fn from_any(spec: &AnySpec) -> Result<Self, EngineError> {
        match spec {
            AnySpec::V1(v1) => Ok(StrategyEngine::SignalBased(Interpreter::new(
                v1,
                Side::Long,
            )?)),
            AnySpec::V2(v2) => Self::build(v2),
        }
    }

    /// Advance indicator/cadence state on a bar the runtime will NOT trade on
    /// (warm-up history, backlog replay). Never touches position tracking,
    /// buy counters or kill switches -- see each interpreter's `warm`.
    pub fn warm(&mut self, symbol: &str, bar: &Bar) {
        match self {
            StrategyEngine::SignalBased(interp) => interp.warm(symbol, bar),
            StrategyEngine::Dca(dca) => dca.warm(symbol, bar),
        }
    }

    pub fn on_bar(&mut self, symbol: &str, bar: &Bar, ctx: &EvalCtx) -> Vec<Intent> {
        match self {
            StrategyEngine::SignalBased(interp) => interp.on_bar(symbol, bar, ctx),
            StrategyEngine::Dca(dca) => dca.on_bar(symbol, bar, ctx),
        }
    }

    /// Each signal's part in the last decision on `symbol`
    /// ([`Interpreter::readings`]); a DCA spec has no signals.
    pub fn readings(&self, symbol: &str) -> Vec<crate::SignalReading> {
        match self {
            StrategyEngine::SignalBased(interp) => interp.readings(symbol),
            StrategyEngine::Dca(_) => Vec::new(),
        }
    }

    /// Why the last decision on `symbol` had an entry signal and no entry
    /// ([`Interpreter::entry_block`]); a DCA spec has no signals.
    pub fn entry_block(&self, symbol: &str) -> Option<crate::EntryBlock> {
        match self {
            StrategyEngine::SignalBased(interp) => interp.entry_block(symbol),
            StrategyEngine::Dca(_) => None,
        }
    }

    /// When an order decided on `bar` is submitted, in the bar clock: at the
    /// bar's CLOSE (`ts_ns` is its start). The backtester stamps a queued
    /// entry's [`crate::WorkingOrder::submitted_ns`] with this, where live
    /// carries the broker's own `submitted_at`, so [`crate::bars_rested`]
    /// reads both the same (#154). DCA never gates on a working order, so its
    /// value is only for completeness.
    pub fn submission_ns(&self, bar: &Bar) -> i64 {
        match self {
            StrategyEngine::SignalBased(interp) => interp.submission_ns(bar),
            StrategyEngine::Dca(_) => bar.ts_ns,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::spec::{
        DataFeed, Entry, EntryRule, Evaluate, Exit, OrderType, Risk, Schedule,
        Signal as SpecSignal, SignalBasedBody, Sizing, SpecAssetClass, SpecSide, Timeframe,
        Universe, UniverseStatic,
    };
    use rust_decimal::Decimal;

    fn signal_based_v2_spec() -> StrategySpecV2 {
        StrategySpecV2 {
            spec_version: "0.2".to_string(),
            id: "engine-test-v2".to_string(),
            name: None,
            notes: None,
            kind: Kind::SignalBased(SignalBasedBody {
                side: SpecSide::Long,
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
            }),
        }
    }

    fn dca_v2_spec() -> StrategySpecV2 {
        StrategySpecV2 {
            spec_version: "0.2".to_string(),
            id: "dca-engine-test".to_string(),
            name: None,
            notes: None,
            kind: Kind::Dca(contracts::spec::DcaSpec {
                universe: Universe::Static(UniverseStatic {
                    asset_class: SpecAssetClass::Crypto,
                    symbols: vec!["BTC-USD.X".to_string()],
                }),
                buy_amount: Decimal::from(100),
                cadence: contracts::spec::Cadence::EveryNBars { every_n_bars: 1 },
                max_buys: None,
                max_invested: None,
                take_profit_pct: None,
                risk: Risk {
                    max_positions: 1,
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
            }),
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

    fn healthy_ctx<'a>(positions: &'a [crate::Position]) -> EvalCtx<'a> {
        EvalCtx {
            positions,
            working_orders: Some(&[]),
            equity: Decimal::from(100_000),
            day_start_equity: Decimal::from(100_000),
            peak_equity: Decimal::from(100_000),
            news: None,
            funding: None,
        }
    }

    #[test]
    fn build_dispatches_signal_based_kind_and_drives_it() {
        let spec = signal_based_v2_spec();
        let mut engine = StrategyEngine::build(&spec).unwrap();
        assert!(matches!(engine, StrategyEngine::SignalBased(_)));
        let no_positions: Vec<crate::Position> = Vec::new();
        // Warm-up bar (SmaCross(1,2) needs 2 closes): first on_bar is always empty.
        let intents = engine.on_bar("AAPL.US", &bar(10, 0), &healthy_ctx(&no_positions));
        assert_eq!(intents, vec![]);
    }

    // Regression guard for the critical dependency this task closes: `build`
    // used to drop `body.side` entirely when constructing the v0.1-shaped
    // adapter it feeds `Interpreter::new`. Drives a `side: Short` v0.2 spec
    // through the full `build` -> `on_bar` path (not just `Interpreter::new`
    // directly) and asserts the emitted `Enter` carries `Side::Short`.
    #[test]
    fn build_threads_a_short_side_from_the_v0_2_spec_into_the_interpreter() {
        let mut spec = signal_based_v2_spec();
        if let Kind::SignalBased(body) = &mut spec.kind {
            body.side = SpecSide::Short;
        }
        let mut engine = StrategyEngine::build(&spec).unwrap();
        let no_positions: Vec<crate::Position> = Vec::new();
        let day_ns = 86_400_000_000_000i64;

        let i1 = engine.on_bar("AAPL.US", &bar(10, 0), &healthy_ctx(&no_positions));
        assert_eq!(i1, vec![]);
        let i2 = engine.on_bar("AAPL.US", &bar(10, day_ns), &healthy_ctx(&no_positions));
        assert_eq!(i2, vec![]);
        let i3 = engine.on_bar("AAPL.US", &bar(12, day_ns * 2), &healthy_ctx(&no_positions));
        assert_eq!(
            i3,
            vec![Intent::Enter {
                symbol: "AAPL.US".to_string(),
                side: Side::Short,
                target_fraction: Decimal::new(25, 2),
                exit_override: Default::default(),
            }]
        );
    }

    #[test]
    fn build_dispatches_dca_kind_and_drives_it() {
        let spec = dca_v2_spec();
        let mut engine = StrategyEngine::build(&spec).unwrap();
        assert!(matches!(engine, StrategyEngine::Dca(_)));
        let no_positions: Vec<crate::Position> = Vec::new();
        // every_n_bars:1 fires on the very first bar.
        let intents = engine.on_bar("BTC-USD.X", &bar(100, 0), &healthy_ctx(&no_positions));
        assert!(matches!(intents.as_slice(), [Intent::Buy { .. }]));
    }

    #[test]
    fn from_any_maps_a_v1_spec_to_signal_based() {
        let v1 = StrategySpec {
            spec_version: "0.1".to_string(),
            id: "v1-test".to_string(),
            name: None,
            notes: None,
            universe: Universe::Static(UniverseStatic {
                asset_class: SpecAssetClass::UsEquity,
                symbols: vec!["AAPL.US".to_string()],
            }),
            data: vec![DataFeed::Bars1m],
            signals: vec![SpecSignal::SmaCross {
                id: "fs".to_string(),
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
        };
        let engine = StrategyEngine::from_any(&AnySpec::V1(v1)).unwrap();
        assert!(matches!(engine, StrategyEngine::SignalBased(_)));
    }

    #[test]
    fn build_propagates_signal_based_new_errors() {
        let mut spec = signal_based_v2_spec();
        if let Kind::SignalBased(body) = &mut spec.kind {
            body.exit.stop_loss_pct = 150.0; // out of (0,100) range -> Interpreter::new rejects
        }
        assert!(StrategyEngine::build(&spec).is_err());
    }

    #[test]
    fn build_propagates_dca_new_errors() {
        let mut spec = dca_v2_spec();
        if let Kind::Dca(dca) = &mut spec.kind {
            if let Universe::Static(u) = &mut dca.universe {
                u.symbols.push("ETH-USD.X".to_string()); // multi-symbol -> DcaInterpreter::new rejects
            }
        }
        assert!(StrategyEngine::build(&spec).is_err());
    }
}
