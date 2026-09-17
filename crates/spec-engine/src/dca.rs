//! `DcaInterpreter`: a pure, deterministic dollar-cost-averaging interpreter.
//! Cadence is computed from `bar.ts_ns` / a bar counter — never wall clock (see the
//! plan's flagged cadence-math assumptions). Reuses `crate::risk::check_kill_switches`
//! for the same portfolio-level kill switches `Interpreter` checks.

use contracts::spec::{Cadence, CadenceNamed, DcaSpec, Universe};
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;

use crate::risk::{check_kill_switches, RiskParams};
use crate::{checked_pct_level, Bar, EngineError, EvalCtx, ExitReason, Intent};

const NS_PER_DAY: i64 = 86_400_000_000_000;

#[derive(Debug, Clone, Copy)]
struct DcaState {
    bars_seen: u32,
    last_fired_bucket: Option<i64>,
    buys_done: u32,
    invested: Decimal,
    /// Whether the first LIVE bar has reconciled the counters against the
    /// account (#85). A process starts at zero whatever the broker holds.
    reconciled: bool,
}

/// THE dollar-cost-averaging interpreter. See module docs.
pub struct DcaInterpreter {
    symbol: String,
    buy_amount: Decimal,
    cadence: Cadence,
    max_buys: Option<u32>,
    max_invested: Option<Decimal>,
    take_profit_pct: Option<Decimal>,
    risk_params: RiskParams,
    state: DcaState,
}

impl DcaInterpreter {
    /// Cross-field validation, mirroring `Interpreter::new`'s posture: never panics,
    /// returns `EngineError::InvalidSpec` on anything the schema doesn't already
    /// guarantee (single-symbol `Universe::Static`, positive `buy_amount`, etc).
    pub fn new(spec: &DcaSpec) -> Result<Self, EngineError> {
        let symbol = match &spec.universe {
            Universe::Static(u) if u.symbols.len() == 1 => u.symbols[0].clone(),
            Universe::Static(_) => {
                return Err(EngineError::InvalidSpec(
                    "dca universe must have exactly one symbol".into(),
                ))
            }
            Universe::Screen(_) => {
                return Err(EngineError::InvalidSpec(
                    "dca does not support Universe::Screen (single-symbol v1)".into(),
                ))
            }
        };
        if spec.buy_amount <= Decimal::ZERO {
            return Err(EngineError::InvalidSpec(
                "buy_amount must be positive".into(),
            ));
        }
        if let Some(max_buys) = spec.max_buys {
            if max_buys == 0 {
                return Err(EngineError::InvalidSpec(
                    "max_buys must be > 0 if set".into(),
                ));
            }
        }
        if let Some(max_invested) = spec.max_invested {
            if max_invested < spec.buy_amount {
                return Err(EngineError::InvalidSpec(
                    "max_invested must be >= buy_amount".into(),
                ));
            }
        }
        let take_profit_pct = spec
            .take_profit_pct
            .map(|v| crate::f64_to_decimal("take_profit_pct", v))
            .transpose()?;
        if let Some(tp) = take_profit_pct {
            if tp <= Decimal::ZERO {
                return Err(EngineError::InvalidSpec(
                    "take_profit_pct must be positive".into(),
                ));
            }
        }
        if let Cadence::EveryNBars { every_n_bars } = spec.cadence {
            if every_n_bars == 0 {
                return Err(EngineError::InvalidSpec(
                    "cadence.every_n_bars must be >= 1".into(),
                ));
            }
        }
        let risk_params = RiskParams {
            max_positions: spec.risk.max_positions,
            max_gross_exposure: crate::f64_to_decimal(
                "risk.max_gross_exposure",
                spec.risk.max_gross_exposure,
            )?,
            daily_loss_kill_pct: crate::f64_to_decimal(
                "risk.daily_loss_kill_pct",
                spec.risk.daily_loss_kill_pct,
            )?,
            max_drawdown_kill_pct: crate::f64_to_decimal(
                "risk.max_drawdown_kill_pct",
                spec.risk.max_drawdown_kill_pct,
            )?,
        };
        Ok(Self {
            symbol,
            buy_amount: spec.buy_amount,
            cadence: spec.cadence,
            max_buys: spec.max_buys,
            max_invested: spec.max_invested,
            take_profit_pct,
            risk_params,
            state: DcaState {
                bars_seen: 0,
                last_fired_bucket: None,
                buys_done: 0,
                invested: Decimal::ZERO,
                reconciled: false,
            },
        })
    }

    /// The resolved single symbol this interpreter trades (see the plan's flagged
    /// universe/symbol-resolution assumption).
    pub fn symbol(&self) -> &str {
        &self.symbol
    }

    fn cadence_bucket(&self, ts_ns: i64) -> i64 {
        match self.cadence {
            Cadence::Named(CadenceNamed::Daily) => ts_ns.div_euclid(NS_PER_DAY),
            // Deterministic 7-day epoch bucket, NOT calendar-ISO-week-aligned — see
            // the plan's flagged cadence-math assumption for why.
            Cadence::Named(CadenceNamed::Weekly) => ts_ns.div_euclid(NS_PER_DAY).div_euclid(7),
            Cadence::EveryNBars { every_n_bars } => {
                let n = i64::from(every_n_bars.max(1));
                i64::from(self.state.bars_seen.saturating_sub(1)).div_euclid(n)
            }
        }
    }

    /// Advance the CADENCE on a bar the runtime will not trade on -- warm-up
    /// history and a backlog replay (#85).
    ///
    /// Never counts a buy: replaying through `on_bar` did, so a `max_buys` spec
    /// warmed on enough history reached its cap before trading live. It does
    /// record the bucket: a runner restarted mid-bucket cannot tell whether
    /// this bucket's buy already went out, and a duplicate buy is the worse
    /// error, so it resumes at the next bucket.
    pub fn warm(&mut self, _symbol: &str, bar: &Bar) {
        self.state.bars_seen += 1;
        self.state.last_fired_bucket = Some(self.cadence_bucket(bar.ts_ns));
    }

    /// Feed one symbol's closed timeframe-bar. Returns the intents this close
    /// produces (possibly empty). Pure w.r.t. inputs; deterministic.
    pub fn on_bar(&mut self, symbol: &str, bar: &Bar, ctx: &EvalCtx) -> Vec<Intent> {
        let mut intents = Vec::new();

        if let Some(reason) = check_kill_switches(
            &self.risk_params,
            ctx.equity,
            ctx.day_start_equity,
            ctx.peak_equity,
        ) {
            intents.push(Intent::Halt { reason });
            return intents;
        }

        // First live bar: an existing position was bought by earlier runs of
        // this strategy, so its cost basis is already spent against
        // `max_invested` and its buys against `max_buys`. Without this every
        // restart re-opened the whole budget.
        if !self.state.reconciled {
            self.state.reconciled = true;
            if let Some(held) = ctx.positions.iter().find(|p| p.symbol == symbol) {
                let cost = (held.qty * held.avg_price).abs();
                if cost > self.state.invested {
                    self.state.invested = cost;
                }
                let buys = (cost / self.buy_amount)
                    .round()
                    .to_u32()
                    .unwrap_or(u32::MAX);
                self.state.buys_done = self.state.buys_done.max(buys);
            }
        }

        self.state.bars_seen += 1;

        if let Some(tp_pct) = self.take_profit_pct {
            if let Some(position) = ctx.positions.iter().find(|p| p.symbol == symbol) {
                if let Some(target) = checked_pct_level(position.avg_price, tp_pct, true) {
                    if bar.close >= target {
                        intents.push(Intent::Exit {
                            symbol: symbol.to_string(),
                            reason: ExitReason::TakeProfit,
                        });
                        self.state.buys_done = 0;
                        self.state.invested = Decimal::ZERO;
                        self.state.last_fired_bucket = None;
                        return intents;
                    }
                }
            }
        }

        let bucket = self.cadence_bucket(bar.ts_ns);
        if self.state.last_fired_bucket != Some(bucket) {
            self.state.last_fired_bucket = Some(bucket);
            let under_max_buys = self.max_buys.is_none_or(|m| self.state.buys_done < m);
            let under_max_invested = match self.max_invested {
                None => true,
                Some(cap) => self
                    .state
                    .invested
                    .checked_add(self.buy_amount)
                    .is_some_and(|total| total <= cap),
            };
            if under_max_buys && under_max_invested {
                intents.push(Intent::Buy {
                    symbol: symbol.to_string(),
                    notional: self.buy_amount,
                });
                self.state.buys_done += 1;
                if let Some(sum) = self.state.invested.checked_add(self.buy_amount) {
                    self.state.invested = sum;
                }
            }
        }

        intents
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Position;
    use contracts::spec::{Evaluate, Risk, Schedule, SpecAssetClass, Timeframe, UniverseStatic};
    use proptest::prelude::*;

    fn base_spec() -> DcaSpec {
        DcaSpec {
            universe: Universe::Static(UniverseStatic {
                asset_class: SpecAssetClass::Crypto,
                symbols: vec!["BTC-USD.X".to_string()],
            }),
            buy_amount: Decimal::from(100),
            cadence: Cadence::EveryNBars { every_n_bars: 3 },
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

    fn healthy_ctx(positions: &[Position]) -> EvalCtx<'_> {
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

    // --- warm and restart (#85) ---

    const DAY: i64 = NS_PER_DAY;

    fn daily(max_buys: Option<u32>, max_invested: Option<i64>) -> DcaSpec {
        let mut spec = base_spec();
        spec.cadence = Cadence::Named(CadenceNamed::Daily);
        spec.max_buys = max_buys;
        spec.max_invested = max_invested.map(Decimal::from);
        spec
    }

    /// #85. Warm-up replayed history through `on_bar`, which counted a buy for
    /// every cadence bucket even though the intents were discarded. A
    /// `max_buys: 2` spec warmed on a week of daily bars reached its cap before
    /// the first live bar and never bought at all.
    #[test]
    fn warming_does_not_consume_max_buys() {
        let mut dca = DcaInterpreter::new(&daily(Some(2), None)).unwrap();
        for d in 0..5 {
            dca.warm("BTC-USD.X", &bar(100, d * DAY));
        }
        let out = dca.on_bar("BTC-USD.X", &bar(100, 5 * DAY), &healthy_ctx(&[]));
        assert!(matches!(out.as_slice(), [Intent::Buy { .. }]), "{out:?}");
    }

    /// Warm-up DOES track the cadence: a runner restarted mid-bucket cannot
    /// know whether this bucket's buy already went out, and buying twice is the
    /// worse error. It resumes at the next bucket.
    #[test]
    fn warming_tracks_the_cadence_so_a_restart_does_not_double_buy_the_bucket() {
        let mut dca = DcaInterpreter::new(&daily(None, None)).unwrap();
        dca.warm("BTC-USD.X", &bar(100, 10 * DAY));
        let same_day = dca.on_bar(
            "BTC-USD.X",
            &bar(100, 10 * DAY + 3_600_000_000_000),
            &healthy_ctx(&[]),
        );
        assert!(same_day.is_empty(), "{same_day:?}");
        let next_day = dca.on_bar("BTC-USD.X", &bar(100, 11 * DAY), &healthy_ctx(&[]));
        assert!(
            matches!(next_day.as_slice(), [Intent::Buy { .. }]),
            "{next_day:?}"
        );
    }

    /// A restarted runner used to begin at `invested = 0` whatever the account
    /// held, so every restart re-opened the whole `max_invested` budget. The
    /// first live bar adopts the broker's cost basis as already invested.
    #[test]
    fn a_held_position_counts_against_the_budget_after_a_restart() {
        let mut dca = DcaInterpreter::new(&daily(None, Some(300))).unwrap();
        let held = vec![Position {
            symbol: "BTC-USD.X".into(),
            qty: Decimal::from(2),
            avg_price: Decimal::from(100),
        }];
        let first = dca.on_bar("BTC-USD.X", &bar(100, 20 * DAY), &healthy_ctx(&held));
        assert!(
            matches!(first.as_slice(), [Intent::Buy { .. }]),
            "200 + 100 fits: {first:?}"
        );
        let second = dca.on_bar("BTC-USD.X", &bar(100, 21 * DAY), &healthy_ctx(&held));
        assert!(second.is_empty(), "the 300 budget is spent: {second:?}");
    }

    #[test]
    fn every_n_bars_cadence_fires_on_the_first_bar_then_every_n_bars() {
        let spec = base_spec(); // every_n_bars: 3
        let mut dca = DcaInterpreter::new(&spec).unwrap();
        let no_positions: Vec<Position> = Vec::new();
        let mut fired = Vec::new();
        for i in 1..=7 {
            let intents = dca.on_bar("BTC-USD.X", &bar(100, i), &healthy_ctx(&no_positions));
            fired.push(!intents.is_empty());
        }
        // bars_seen 1..7 -> buckets 0,0,0,1,1,1,2 -> fires on bar 1, 4, 7.
        assert_eq!(fired, vec![true, false, false, true, false, false, true]);
    }

    #[test]
    fn max_buys_stops_further_buys_once_the_cap_is_reached() {
        let mut spec = base_spec();
        spec.max_buys = Some(3);
        let mut dca = DcaInterpreter::new(&spec).unwrap();
        let no_positions: Vec<Position> = Vec::new();
        let mut buys = 0;
        for i in 1..=10 {
            let intents = dca.on_bar("BTC-USD.X", &bar(100, i), &healthy_ctx(&no_positions));
            if matches!(intents.as_slice(), [Intent::Buy { .. }]) {
                buys += 1;
            }
        }
        assert_eq!(buys, 3); // capped at max_buys despite bars 1,4,7,10 all being cadence hits
    }

    #[test]
    fn max_invested_caps_further_buys_even_under_max_buys() {
        let mut spec = base_spec();
        spec.max_invested = Some(Decimal::from(250)); // buy_amount=100: fits twice (200), not thrice (300)
        let mut dca = DcaInterpreter::new(&spec).unwrap();
        let no_positions: Vec<Position> = Vec::new();
        let i1 = dca.on_bar("BTC-USD.X", &bar(100, 1), &healthy_ctx(&no_positions));
        let i2 = dca.on_bar("BTC-USD.X", &bar(100, 2), &healthy_ctx(&no_positions));
        let i3 = dca.on_bar("BTC-USD.X", &bar(100, 3), &healthy_ctx(&no_positions));
        let i4 = dca.on_bar("BTC-USD.X", &bar(100, 4), &healthy_ctx(&no_positions)); // next cadence hit (bucket1)
        let i5 = dca.on_bar("BTC-USD.X", &bar(100, 5), &healthy_ctx(&no_positions));
        let i6 = dca.on_bar("BTC-USD.X", &bar(100, 6), &healthy_ctx(&no_positions));
        let i7 = dca.on_bar("BTC-USD.X", &bar(100, 7), &healthy_ctx(&no_positions)); // next cadence hit (bucket2)
        assert!(matches!(i1.as_slice(), [Intent::Buy { .. }]));
        assert_eq!(i2, vec![]); // same bucket as i1, not a new cadence hit
        assert_eq!(i3, vec![]); // same bucket as i1
        assert!(matches!(i4.as_slice(), [Intent::Buy { .. }])); // new bucket, second buy (invested now 200)
        assert_eq!(i5, vec![]); // same bucket as i4
        assert_eq!(i6, vec![]); // same bucket as i4
        assert_eq!(i7, vec![]); // new bucket, but 200+100=300 > max_invested(250) -> capped
    }

    #[test]
    fn take_profit_pct_exits_the_whole_position_and_resets_cadence() {
        let mut spec = base_spec();
        spec.take_profit_pct = Some(20.0);
        let mut dca = DcaInterpreter::new(&spec).unwrap();
        let held = vec![Position {
            symbol: "BTC-USD.X".to_string(),
            qty: Decimal::from(1),
            avg_price: Decimal::from(100),
        }];
        // bar 1: no cadence check reached (target = 120; close=121 triggers first).
        let i1 = dca.on_bar("BTC-USD.X", &bar(121, 1), &healthy_ctx(&held));
        assert_eq!(
            i1,
            vec![Intent::Exit {
                symbol: "BTC-USD.X".to_string(),
                reason: ExitReason::TakeProfit
            }]
        );
        // bar 2: flat again (no position in ctx); cadence was reset -> fires immediately.
        let no_positions: Vec<Position> = Vec::new();
        let i2 = dca.on_bar("BTC-USD.X", &bar(100, 2), &healthy_ctx(&no_positions));
        assert!(matches!(i2.as_slice(), [Intent::Buy { .. }]));
    }

    #[test]
    fn daily_cadence_fires_once_per_utc_day_from_ts_ns() {
        let mut spec = base_spec();
        spec.cadence = Cadence::Named(CadenceNamed::Daily);
        let mut dca = DcaInterpreter::new(&spec).unwrap();
        let no_positions: Vec<Position> = Vec::new();
        let day_ns = NS_PER_DAY;
        let mut fired = Vec::new();
        for ts in [0, 1_000, 2_000, day_ns, day_ns + 1_000] {
            let intents = dca.on_bar("BTC-USD.X", &bar(100, ts), &healthy_ctx(&no_positions));
            fired.push(!intents.is_empty());
        }
        assert_eq!(fired, vec![true, false, false, true, false]);
    }

    #[test]
    fn weekly_cadence_fires_once_per_seven_day_epoch_window() {
        let mut spec = base_spec();
        spec.cadence = Cadence::Named(CadenceNamed::Weekly);
        let mut dca = DcaInterpreter::new(&spec).unwrap();
        let no_positions: Vec<Position> = Vec::new();
        let day_ns = NS_PER_DAY;
        let mut fired = Vec::new();
        for day in 0..9 {
            let intents = dca.on_bar(
                "BTC-USD.X",
                &bar(100, day * day_ns),
                &healthy_ctx(&no_positions),
            );
            fired.push(!intents.is_empty());
        }
        // days 0..6 are bucket 0 (fires day 0 only); days 7,8 are bucket 1 (fires day 7 only).
        assert_eq!(
            fired,
            vec![true, false, false, false, false, false, false, true, false]
        );
    }

    #[test]
    fn risk_kill_switch_halts_and_suppresses_the_buy() {
        let spec = base_spec();
        let mut dca = DcaInterpreter::new(&spec).unwrap();
        let no_positions: Vec<Position> = Vec::new();
        let ctx = EvalCtx {
            positions: &no_positions,
            working_orders: Some(&[]),
            equity: Decimal::from(40_000), // floor = 100_000*0.5 = 50_000
            day_start_equity: Decimal::from(100_000),
            peak_equity: Decimal::from(100_000),
            news: None,
            funding: None,
        };
        let intents = dca.on_bar("BTC-USD.X", &bar(100, 1), &ctx);
        assert_eq!(
            intents,
            vec![Intent::Halt {
                reason: crate::HaltReason::DailyLossKill
            }]
        );
    }

    #[test]
    fn new_rejects_a_multi_symbol_or_screen_universe() {
        let mut spec = base_spec();
        if let Universe::Static(u) = &mut spec.universe {
            u.symbols.push("ETH-USD.X".to_string());
        }
        assert!(DcaInterpreter::new(&spec).is_err());
    }

    #[test]
    fn new_rejects_max_invested_below_buy_amount() {
        let mut spec = base_spec();
        spec.max_invested = Some(Decimal::from(50)); // < buy_amount(100)
        assert!(DcaInterpreter::new(&spec).is_err());
    }

    proptest! {
        // Determinism: two fresh DcaInterpreters fed the identical bar+ctx sequence
        // emit identical intents at every step — the same guarantee
        // `Interpreter`'s own `on_bar_is_deterministic` proptest establishes for
        // signal_based.
        #[test]
        fn on_bar_is_deterministic(closes in prop::collection::vec(1i64..=1000, 3..15), n in 1u32..=5) {
            let mut spec = base_spec();
            spec.cadence = Cadence::EveryNBars { every_n_bars: n };
            let mut dca_a = DcaInterpreter::new(&spec).unwrap();
            let mut dca_b = DcaInterpreter::new(&spec).unwrap();
            let no_positions: Vec<Position> = Vec::new();

            for (i, close) in closes.into_iter().enumerate() {
                let b = bar(close, i as i64 * NS_PER_DAY);
                let intents_a = dca_a.on_bar("BTC-USD.X", &b, &healthy_ctx(&no_positions));
                let intents_b = dca_b.on_bar("BTC-USD.X", &b, &healthy_ctx(&no_positions));
                prop_assert_eq!(intents_a, intents_b);
            }
        }
    }
}
