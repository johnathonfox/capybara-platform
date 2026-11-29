//! The pipeline `main()` used to run entirely inline before the Slice M lib
//! lift: extract the four things every spec kind needs uniformly
//! (`run_inputs`), resolve the single backtest symbol, and drive the full
//! parse→engine→roll-up→run→report flow (`run_backtest`) without touching
//! the filesystem — `main.rs` now owns ONLY argument parsing and file IO
//! around this. No behavior change from the pre-lift `main.rs`: every line
//! below is the same computation, just relocated so `tools/promote` (Slice
//! M) can call `run_backtest` directly, deterministically, with no
//! subprocess.

use contracts::spec::{AnySpec, Exit, Kind, Timeframe, Universe};
use rust_decimal::Decimal;
use spec_engine::StrategyEngine;

use crate::fills::FillConfig;
use crate::report::Report;

/// What `run_inputs` extracts per kind: the fields `main()` needs regardless of
/// which spec variant it parsed.
pub struct RunInputs<'a> {
    pub id: &'a str,
    pub universe: &'a Universe,
    pub timeframe: Timeframe,
    pub exit_for_fills: Exit,
}

/// Extract the four things `main()` needs uniformly from either spec version/kind.
/// The `dca` arm's `exit_for_fills` is a synthetic `Exit` — see this plan's Task 6
/// design note on why the sentinel `stop_loss_pct` is safe (DCA never emits
/// StopLoss/TrailingStop/TimeStop).
pub fn run_inputs(any_spec: &AnySpec) -> RunInputs<'_> {
    match any_spec {
        AnySpec::V1(v1) => RunInputs {
            id: &v1.id,
            universe: &v1.universe,
            timeframe: v1.schedule.timeframe,
            exit_for_fills: v1.exit.clone(),
        },
        AnySpec::V2(v2) => match &v2.kind {
            Kind::SignalBased(body) => RunInputs {
                id: &v2.id,
                universe: &body.universe,
                timeframe: body.schedule.timeframe,
                exit_for_fills: body.exit.clone(),
            },
            Kind::Dca(dca) => RunInputs {
                id: &v2.id,
                universe: &dca.universe,
                timeframe: dca.schedule.timeframe,
                exit_for_fills: Exit {
                    stop_loss_pct: 100.0,
                    take_profit_pct: dca.take_profit_pct,
                    trailing_stop_pct: None,
                    time_stop_bars: None,
                    atr: None,
                },
            },
        },
    }
}

/// v1 backtests are single-symbol: a `Universe::Static` with exactly one symbol.
/// `Universe::Screen` resolution and multi-symbol runs are out of scope.
pub fn resolve_single_symbol(universe: &Universe) -> anyhow::Result<String> {
    match universe {
        Universe::Static(u) if u.symbols.len() == 1 => Ok(u.symbols[0].clone()),
        Universe::Static(_) => anyhow::bail!(
            "backtester v1 supports exactly one symbol per run (multi-symbol is out of scope)"
        ),
        Universe::Screen(_) => anyhow::bail!(
            "backtester v1 does not resolve Universe::Screen — pass a Universe::Static spec"
        ),
    }
}

/// The three CLI-supplied numeric knobs `run_backtest` needs that aren't
/// derivable from the spec itself.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BacktestConfig {
    pub capital: Decimal,
    /// Baseline friction, charged unless an asset-class override applies.
    /// Historically the only knob, and calibrated for Alpaca's ~25bps CRYPTO
    /// shave.
    pub fee_bps: Decimal,
    pub slippage_bps: Decimal,
    /// Friction for a US-EQUITY spec, overriding the baseline when `Some`.
    ///
    /// One knob could not model two asset classes, and the harsher figure was
    /// applied to both: Alpaca charges NO commission on US equities, so every
    /// equity strategy was paying ~50bps a round trip it would never pay. That
    /// is not a scaling error — measured 2026-08-18, the phantom fee eroded
    /// `soxs-intraday-mean-reversion` v3 until `max_drawdown_kill` HALTED it in
    /// month seven of a three-year window (162 trades instead of 1,042), so the
    /// verdict described a strategy that had been switched off rather than one
    /// that had traded. At realistic cost the same spec is roughly flat over 30
    /// days (-0.04%) against the -2.60% the global knob reported.
    ///
    /// `None` keeps the baseline for every spec — the exact previous behaviour,
    /// which is what every test that does not care about friction wants.
    pub equity_fee_bps: Option<Decimal>,
    pub equity_slippage_bps: Option<Decimal>,
    /// Slippage charged on pre-market/after-hours bars. Applied ONLY to a spec
    /// whose `schedule.sessions` is `extended` — see `FillConfig::for_bar`.
    pub extended_slippage_bps: Decimal,
}

/// Drive the full backtest pipeline over already-validated `any_spec` and
/// already-parsed 1-minute `raw_bars`: build the engine, resolve the single
/// symbol, roll bars up to the spec's timeframe, run the bar loop, and
/// assemble the `Report`. Exactly the computation `main()` used to run
/// inline — this is the lib surface `tools/promote` links directly (no
/// subprocess, deterministic).
pub fn run_backtest(
    any_spec: &AnySpec,
    raw_bars: &[spec_engine::Bar],
    cfg: &BacktestConfig,
) -> anyhow::Result<Report> {
    let mut engine = StrategyEngine::from_any(any_spec)
        .map_err(|e| anyhow::anyhow!("invalid spec (engine): {e}"))?;
    let inputs = run_inputs(any_spec);
    let symbol = resolve_single_symbol(inputs.universe)?;
    let rolled = spec_engine::timeframe::roll_up(raw_bars, inputs.timeframe);

    // Resolved HERE, from the spec, rather than by each caller. core-api and
    // agent-runner both build a `BacktestConfig`, and the last time the two
    // configured the same thing independently they diverged for weeks (the
    // factory judged on 30 days while the gate judged on 1095). `run_backtest`
    // already holds the spec, so the choice cannot drift.
    let is_equity = any_spec.is_us_equity();
    let fill_config = FillConfig {
        fee_bps: match (is_equity, cfg.equity_fee_bps) {
            (true, Some(fee)) => fee,
            _ => cfg.fee_bps,
        },
        slippage_bps: match (is_equity, cfg.equity_slippage_bps) {
            (true, Some(slip)) => slip,
            _ => cfg.slippage_bps,
        },
        // Set only when the SPEC asked for extended sessions. A regular-session
        // spec never touches the extended figure even if one is configured, and
        // crypto has no session to charge differently for.
        extended_slippage_bps: (any_spec.equity_sessions()
            == Some(contracts::spec::Sessions::Extended))
        .then_some(cfg.extended_slippage_bps),
        // The bars below are rolled to this width; a broker-held leg is judged
        // over the whole of it (`F-3`).
        bar_width_ns: spec_engine::timeframe::bucket_width_ns(inputs.timeframe),
    };
    let output = crate::engine::run(
        &mut engine,
        &inputs.exit_for_fills,
        &symbol,
        &rolled,
        cfg.capital,
        &fill_config,
    );
    Ok(Report::from_output(inputs.id, cfg.capital, output))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bars;
    use crate::engine;
    use crate::report;
    use contracts::spec::{
        DataFeed, Entry, EntryRule, Evaluate, OrderType, Risk, Schedule, Signal as SpecSignal,
        SignalBasedBody, Sizing, SpecAssetClass, SpecSide, StrategySpec, StrategySpecV2,
        UniverseStatic,
    };

    /// SmaCross(1,2), 5% stop, FixedFraction 25%, D1 — built directly
    /// against `contracts::spec` (spec-engine's own private test helper of
    /// the same shape isn't exported).
    /// A US-equity spec must be charged the EQUITY friction, and a crypto spec
    /// the baseline — decided from the spec inside `run_backtest`, so core-api
    /// and agent-runner cannot configure it differently. The last time those
    /// two set the same term independently they diverged for weeks.
    ///
    /// Asserted through fee-driven P&L rather than by inspecting a struct: a
    /// punitive equity fee must move an equity backtest's return and leave an
    /// identical crypto one untouched.
    #[test]
    fn equity_friction_overrides_the_baseline_and_crypto_keeps_it() {
        let bars = bars::parse_ndjson(GOLDEN_BARS_NDJSON.as_bytes()).unwrap();
        let equity = AnySpec::V1(golden_spec());
        let mut crypto_spec = golden_spec();
        crypto_spec.universe = Universe::Static(UniverseStatic {
            asset_class: SpecAssetClass::Crypto,
            symbols: vec!["AAPL.US".to_string()],
        });
        let crypto = AnySpec::V1(crypto_spec);

        let base = BacktestConfig {
            capital: Decimal::from(100_000),
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
            extended_slippage_bps: Decimal::ZERO,
            equity_fee_bps: None,
            equity_slippage_bps: None,
        };
        // Same config, but equities are charged a punitive fee.
        let split = BacktestConfig {
            equity_fee_bps: Some(Decimal::from(500)),
            ..base
        };

        let eq_free = run_backtest(&equity, &bars, &base).unwrap();
        let eq_charged = run_backtest(&equity, &bars, &split).unwrap();
        let cx_free = run_backtest(&crypto, &bars, &base).unwrap();
        let cx_charged = run_backtest(&crypto, &bars, &split).unwrap();

        assert_ne!(
            eq_free.metrics.total_return_pct, eq_charged.metrics.total_return_pct,
            "an equity spec must feel the equity override"
        );
        assert_eq!(
            cx_free.metrics.total_return_pct, cx_charged.metrics.total_return_pct,
            "a crypto spec must NOT feel it — that override is the whole point"
        );
    }

    /// `None` keeps the previous behaviour exactly, so every caller that does
    /// not care about asset class is unaffected.
    #[test]
    fn without_an_equity_override_both_classes_pay_the_baseline() {
        let bars = bars::parse_ndjson(GOLDEN_BARS_NDJSON.as_bytes()).unwrap();
        let equity = AnySpec::V1(golden_spec());
        let cfg = |fee: i64| BacktestConfig {
            capital: Decimal::from(100_000),
            fee_bps: Decimal::from(fee),
            slippage_bps: Decimal::ZERO,
            extended_slippage_bps: Decimal::ZERO,
            equity_fee_bps: None,
            equity_slippage_bps: None,
        };
        let free = run_backtest(&equity, &bars, &cfg(0)).unwrap();
        let charged = run_backtest(&equity, &bars, &cfg(500)).unwrap();
        assert_ne!(
            free.metrics.total_return_pct, charged.metrics.total_return_pct,
            "the baseline still applies to equities when no override is set"
        );
    }

    fn golden_spec() -> StrategySpec {
        StrategySpec {
            spec_version: "0.1".to_string(),
            id: "backtester-golden".to_string(),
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

    // 6 flat daily bars (open=high=low=close), closes 10,10,12,11.4,13,20 —
    // the SAME close sequence as spec-engine's own
    // `golden_intent_sequence_over_a_fixed_bar_fixture` test, for
    // decision-parity confidence, with real OHLC so the fill model has
    // valid prices. ts_ns values are `i * 86_400_000_000_000` (day-spaced),
    // written as literals since D1 bucket width equals exactly one day, so
    // `timeframe::roll_up` is a byte-for-byte no-op on this fixture (each
    // bar lands alone in its own bucket).
    const GOLDEN_BARS_NDJSON: &str = concat!(
        "{\"ts_ns\":0,\"open\":\"10.0\",\"high\":\"10.0\",\"low\":\"10.0\",\"close\":\"10.0\",\"volume\":\"100\"}\n",
        "{\"ts_ns\":86400000000000,\"open\":\"10.0\",\"high\":\"10.0\",\"low\":\"10.0\",\"close\":\"10.0\",\"volume\":\"100\"}\n",
        "{\"ts_ns\":172800000000000,\"open\":\"12.0\",\"high\":\"12.0\",\"low\":\"12.0\",\"close\":\"12.0\",\"volume\":\"100\"}\n",
        "{\"ts_ns\":259200000000000,\"open\":\"11.4\",\"high\":\"11.4\",\"low\":\"11.4\",\"close\":\"11.4\",\"volume\":\"100\"}\n",
        "{\"ts_ns\":345600000000000,\"open\":\"13.0\",\"high\":\"13.0\",\"low\":\"13.0\",\"close\":\"13.0\",\"volume\":\"100\"}\n",
        "{\"ts_ns\":432000000000000,\"open\":\"20.0\",\"high\":\"20.0\",\"low\":\"20.0\",\"close\":\"20.0\",\"volume\":\"100\"}\n",
    );

    /// Runs the same pipeline `main()` does (parse spec, parse bars, roll
    /// up, run, build report) without touching the filesystem or CLI
    /// argument parsing — exercises every module from Tasks 1–6 together.
    fn run_golden() -> report::Report {
        let spec = golden_spec();
        let any_spec = AnySpec::V1(spec.clone());
        let mut engine = StrategyEngine::from_any(&any_spec).unwrap();
        let symbol = resolve_single_symbol(&spec.universe).unwrap();
        let raw_bars = bars::parse_ndjson(GOLDEN_BARS_NDJSON.as_bytes()).unwrap();
        let rolled = spec_engine::timeframe::roll_up(&raw_bars, spec.schedule.timeframe);
        let config = FillConfig {
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
            extended_slippage_bps: None,
            bar_width_ns: 0,
        };
        let output = engine::run(
            &mut engine,
            &spec.exit,
            &symbol,
            &rolled,
            Decimal::from(100_000),
            &config,
        );
        report::Report::from_output(&spec.id, Decimal::from(100_000), output)
    }

    // b1=10: fast=10,slow=None -> [] (warmup)
    // b2=10: fast=10,slow=10, not above -> []
    // b3=12: fast=12,slow=11, cross above -> Enter queued
    // b4=11.4: Enter fills at open=11.4 (qty = round(25000/11.4, 8dp) =
    //          2192.98245614 — `fills::resolve_enter` sizes FRACTIONALLY,
    //          never truncated to a whole share/unit, per its own doc
    //          comment and `resolve_enter_sizes_fractional_qty_for_...`
    //          test: whole-unit truncation would zero out small crypto
    //          notionals like 0.005 BTC); that same bar's close(11.4) hits
    //          the INTERPRETER's own 5% stop off its internal entry=12
    //          (level=11.4) -> Exit(StopLoss) queued
    // b5=13: Exit fills at open=13 — our recomputed level is off OUR fill
    //        price 11.4 (plan assumption #3: 11.4*0.95=10.83), not the
    //        interpreter's internal 11.4; this bar is flat, so the fill
    //        lands at 13 either way; pnl=(13-11.4)*2192.98245614=
    //        3508.771929824; interpreter re-enters (cross above again) ->
    //        Enter queued
    // b6=20: Enter fills at open=20 (qty=round(0.25*103508.771929824/20,
    //        8dp)=1293.85964912); still holding at end of data ->
    //        open_position, not force-closed
    //
    // This exercises the full Intent::Exit resolve-and-apply path
    // end-to-end through `engine::run` (queued Exit -> `fills::resolve_exit`
    // -> `portfolio.apply_fill` -> a completed `Trade` in `output.trades`),
    // not just in isolation — b4's stop-loss decision resolves and fills on
    // b5, producing exactly one completed `Trade` asserted below. Expected
    // values below are captured from an actual `run_golden()` output (hand
    // arithmetic on the fractional-qty path is error-prone at 8dp) and
    // cross-checked against the pnl/equity identities: pnl =
    // (exit_price - entry_price) * qty, final_equity = starting_capital +
    // pnl (no fees, one closed trade, one still-open position marked at its
    // own fill price so it contributes zero mark-to-market pnl of its own).
    #[test]
    fn golden_report_over_a_fixed_bar_fixture_is_hand_verified() {
        let report = run_golden();
        let day_ns = 86_400_000_000_000i64;
        let final_equity = "103508.771929824".parse::<Decimal>().unwrap();

        let expected_curve = vec![
            engine::EquityPoint {
                ts_ns: 0,
                equity: Decimal::from(100_000),
            },
            engine::EquityPoint {
                ts_ns: day_ns,
                equity: Decimal::from(100_000),
            },
            engine::EquityPoint {
                ts_ns: 2 * day_ns,
                equity: Decimal::from(100_000),
            },
            engine::EquityPoint {
                ts_ns: 3 * day_ns,
                equity: Decimal::from(100_000),
            },
            engine::EquityPoint {
                ts_ns: 4 * day_ns,
                equity: final_equity,
            },
            engine::EquityPoint {
                ts_ns: 5 * day_ns,
                equity: final_equity,
            },
        ];
        assert_eq!(report.equity_curve, expected_curve);

        // The completed round-trip trade: Enter fills on b4, StopLoss Exit
        // decided on b4 and fills on b5 — the whole point of this golden
        // test is proving that round trip resolves through `engine::run`.
        assert_eq!(report.trades.len(), 1);
        assert_eq!(report.metrics.num_trades, 1);
        let trade = &report.trades[0];
        assert_eq!(trade.entry_ts_ns, 3 * day_ns);
        assert_eq!(trade.entry_price, Decimal::new(114, 1));
        assert_eq!(trade.exit_ts_ns, 4 * day_ns);
        assert_eq!(trade.exit_price, Decimal::from(13));
        assert_eq!(trade.qty, "2192.98245614".parse::<Decimal>().unwrap());
        let pnl = "3508.771929824".parse::<Decimal>().unwrap();
        assert_eq!(trade.pnl, pnl);
        assert_eq!(
            trade.pnl,
            (trade.exit_price - trade.entry_price) * trade.qty
        );
        assert_eq!(trade.reason, spec_engine::ExitReason::StopLoss);

        let open = report
            .open_position
            .as_ref()
            .expect("a position should still be open at end of data");
        assert_eq!(open.qty, "1293.85964912".parse::<Decimal>().unwrap());
        assert_eq!(open.avg_price, Decimal::from(20));
        assert_eq!(open.entry_ts_ns, 5 * day_ns);

        assert_eq!(report.halted, None);
        assert_eq!(report.final_equity, final_equity);
        assert_eq!(report.final_equity, Decimal::from(100_000) + pnl);
        assert_eq!(
            report.metrics.total_return_pct,
            "3.50877192982400".parse::<Decimal>().unwrap()
        );
        assert_eq!(report.metrics.max_drawdown_pct, Decimal::ZERO);
        assert_eq!(report.metrics.win_rate_pct, Decimal::from(100));
        assert_eq!(report.metrics.avg_win, pnl);
        assert_eq!(report.metrics.avg_loss, Decimal::ZERO);
        // cagr/sharpe involve `checked_powd`/`sqrt` and are precisely
        // covered by metrics.rs's own known-value tests (Task 6); here we
        // only sanity-check a finite, correctly-signed result rather than
        // re-deriving the irrational exact value.
        assert!(report.metrics.cagr_pct > Decimal::ZERO);
    }

    #[test]
    fn running_the_same_backtest_twice_yields_byte_identical_json() {
        let json_a = run_golden().to_json().unwrap();
        let json_b = run_golden().to_json().unwrap();
        assert_eq!(json_a, json_b);
    }

    fn golden_dca_spec() -> contracts::spec::DcaSpec {
        contracts::spec::DcaSpec {
            universe: Universe::Static(UniverseStatic {
                asset_class: SpecAssetClass::Crypto,
                symbols: vec!["BTC-USD.X".to_string()],
            }),
            buy_amount: Decimal::from(1200),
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
        }
    }

    // 4 flat daily bars, opens 100,100,300,150 — chosen so every accumulate-merge
    // lands on an exact (non-repeating) Decimal; see the plan's Task 7 fixture note.
    const DCA_GOLDEN_BARS_NDJSON: &str = concat!(
        "{\"ts_ns\":0,\"open\":\"100.0\",\"high\":\"100.0\",\"low\":\"100.0\",\"close\":\"100.0\",\"volume\":\"100\"}\n",
        "{\"ts_ns\":86400000000000,\"open\":\"100.0\",\"high\":\"100.0\",\"low\":\"100.0\",\"close\":\"100.0\",\"volume\":\"100\"}\n",
        "{\"ts_ns\":172800000000000,\"open\":\"300.0\",\"high\":\"300.0\",\"low\":\"300.0\",\"close\":\"300.0\",\"volume\":\"100\"}\n",
        "{\"ts_ns\":259200000000000,\"open\":\"150.0\",\"high\":\"150.0\",\"low\":\"150.0\",\"close\":\"150.0\",\"volume\":\"100\"}\n",
    );

    fn run_dca_golden() -> report::Report {
        let dca_spec = golden_dca_spec();
        let any_spec = AnySpec::V2(contracts::spec::StrategySpecV2 {
            spec_version: "0.2".to_string(),
            id: "dca-golden".to_string(),
            name: None,
            notes: None,
            kind: Kind::Dca(dca_spec.clone()),
        });
        let mut engine = StrategyEngine::from_any(&any_spec).unwrap();
        let symbol = resolve_single_symbol(&dca_spec.universe).unwrap();
        let raw_bars = bars::parse_ndjson(DCA_GOLDEN_BARS_NDJSON.as_bytes()).unwrap();
        let rolled = spec_engine::timeframe::roll_up(&raw_bars, dca_spec.schedule.timeframe);
        let exit_for_fills = Exit {
            stop_loss_pct: 100.0, // sentinel: DCA never emits StopLoss/TrailingStop/TimeStop
            take_profit_pct: dca_spec.take_profit_pct,
            trailing_stop_pct: None,
            time_stop_bars: None,
            atr: None,
        };
        let config = FillConfig {
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
            extended_slippage_bps: None,
            bar_width_ns: 0,
        };
        let output = engine::run(
            &mut engine,
            &exit_for_fills,
            &symbol,
            &rolled,
            Decimal::from(100_000),
            &config,
        );
        report::Report::from_output("dca-golden", Decimal::from(100_000), output)
    }

    #[test]
    fn dca_golden_report_accumulates_a_position_via_weighted_average_buys() {
        let report = run_dca_golden();
        let day_ns = 86_400_000_000_000i64;

        let expected_curve = vec![
            engine::EquityPoint {
                ts_ns: 0,
                equity: Decimal::from(100_000),
            },
            engine::EquityPoint {
                ts_ns: day_ns,
                equity: Decimal::from(100_000),
            },
            engine::EquityPoint {
                ts_ns: 2 * day_ns,
                equity: Decimal::from(102_400),
            },
            engine::EquityPoint {
                ts_ns: 3 * day_ns,
                equity: Decimal::from(100_000),
            },
        ];
        assert_eq!(report.equity_curve, expected_curve);
        assert_eq!(report.trades, vec![]); // no take_profit set -> no Exit ever fires

        let open = report
            .open_position
            .as_ref()
            .expect("still accumulating buys at end of data");
        assert_eq!(open.qty, Decimal::from(24));
        assert_eq!(open.avg_price, Decimal::from(150));
        assert_eq!(open.entry_ts_ns, day_ns); // position first opened on bar2's fill
        assert_eq!(open.trailing_high, Decimal::from(300));

        assert_eq!(report.halted, None);
        assert_eq!(report.final_equity, Decimal::from(100_000));
    }

    #[test]
    fn running_the_dca_backtest_twice_yields_byte_identical_json() {
        let json_a = run_dca_golden().to_json().unwrap();
        let json_b = run_dca_golden().to_json().unwrap();
        assert_eq!(json_a, json_b);
    }

    #[test]
    fn resolve_single_symbol_rejects_multi_symbol_and_screen_universes() {
        let mut spec = golden_spec();
        if let Universe::Static(u) = &mut spec.universe {
            u.symbols.push("MSFT.US".to_string());
        }
        assert!(resolve_single_symbol(&spec.universe).is_err());

        let screen_universe = Universe::Screen(contracts::spec::UniverseScreen {
            asset_class: SpecAssetClass::UsEquity,
            screen: contracts::spec::Screen {
                min_adv_usd: None,
                min_price: None,
                max_symbols: None,
            },
        });
        assert!(resolve_single_symbol(&screen_universe).is_err());
    }

    #[test]
    fn run_backtest_matches_the_manual_pipeline_byte_for_byte() {
        // Proves this task's lift changed nothing: driving the SAME golden
        // spec+bars through the new `run_backtest` entry point produces
        // byte-identical JSON to the pre-lift manual pipeline (`run_golden`).
        let spec = golden_spec();
        let any_spec = AnySpec::V1(spec.clone());
        let raw_bars = bars::parse_ndjson(GOLDEN_BARS_NDJSON.as_bytes()).unwrap();
        let report = run_backtest(
            &any_spec,
            &raw_bars,
            &BacktestConfig {
                extended_slippage_bps: Decimal::from(25),
                equity_fee_bps: None,
                equity_slippage_bps: None,
                capital: Decimal::from(100_000),
                fee_bps: Decimal::ZERO,
                slippage_bps: Decimal::ZERO,
            },
        )
        .unwrap();
        assert_eq!(report.to_json().unwrap(), run_golden().to_json().unwrap());
    }

    // --- Short-trading tests (short-trading design doc / plan Task 3) ---
    //
    // Frictionless (fee_bps=slippage_bps=0) throughout, same as the golden
    // tests above, so fill prices land exactly on bar OHLC values and every
    // number below is hand-verifiable. Bar sequences and their resulting
    // Enter/Exit decision bars were cross-checked directly against
    // `spec_engine::Interpreter`/`StrategyEngine` before being pinned here
    // (see `short_backtest_fills_land_exactly_on_the_bars_the_interpreter_itself_decided_to_act_on`
    // below, which re-derives the same decisions independently rather than
    // trusting a comment).

    fn flat_bars(closes: &[i64]) -> Vec<spec_engine::Bar> {
        let day_ns = 86_400_000_000_000i64;
        closes
            .iter()
            .enumerate()
            .map(|(i, &c)| {
                let d = Decimal::from(c);
                spec_engine::Bar {
                    open: d,
                    high: d,
                    low: d,
                    close: d,
                    // Non-zero: a zero-volume bar is now "nothing traded" and
                    // fills nothing (backtester's volume gate).
                    volume: Decimal::ONE,
                    ts_ns: day_ns * i as i64,
                }
            })
            .collect()
    }

    /// SmaCross(1,2) short spec, `stop_loss_pct` configurable per scenario
    /// (short-geometry table: for a short this is ADDED to entry, so any
    /// positive value is valid — no upper-bound requirement like a long's).
    fn short_sma_spec(stop_loss_pct: f64) -> StrategySpecV2 {
        StrategySpecV2 {
            spec_version: "0.2".to_string(),
            id: "short-sma-golden".to_string(),
            name: None,
            notes: None,
            kind: Kind::SignalBased(SignalBasedBody {
                side: SpecSide::Short,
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
                    stop_loss_pct,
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

    fn frictionless_config() -> BacktestConfig {
        BacktestConfig {
            extended_slippage_bps: Decimal::from(25),
            equity_fee_bps: None,
            equity_slippage_bps: None,
            capital: Decimal::from(100_000),
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
        }
    }

    // Bars 10,10,12,9,7,5,3 (day-spaced, flat): SmaCross(1,2) crosses above
    // at bar idx2 (close=12) -> Enter{side:Short} decided, fills at idx3's
    // open (=9). Bar idx3's close (9) is a cross-BELOW (fast<slow) -> a
    // signal-exit decided the SAME bar (nothing else triggers: a 20% short
    // stop off entry=12 sits at 14.4, never reached on a fall), fills at
    // idx4's open (=7). One short trade: entry=9, exit=7 — covered CHEAPER
    // than the sale price, a profit, because price kept falling.
    #[test]
    fn short_strategy_over_falling_bars_yields_a_positive_total_return() {
        let spec = short_sma_spec(20.0);
        let any_spec = AnySpec::V2(spec);
        let bars = flat_bars(&[10, 10, 12, 9, 7, 5, 3]);
        let report = run_backtest(&any_spec, &bars, &frictionless_config()).unwrap();

        assert_eq!(report.trades.len(), 1);
        let trade = &report.trades[0];
        assert_eq!(trade.reason, spec_engine::ExitReason::Signal);
        assert_eq!(trade.entry_price, Decimal::from(9));
        assert_eq!(trade.exit_price, Decimal::from(7));
        assert!(
            trade.qty < Decimal::ZERO,
            "a short position must be a NEGATIVE qty"
        );
        assert_eq!(trade.qty, "-2777.77777778".parse::<Decimal>().unwrap());
        // pnl = (exit - entry) * qty; the SAME formula `apply_fill` uses
        // internally, so this is an identity check, not a re-derivation.
        assert_eq!(
            trade.pnl,
            (trade.exit_price - trade.entry_price) * trade.qty
        );
        assert_eq!(trade.pnl, "5555.55555556".parse::<Decimal>().unwrap());
        assert!(
            trade.pnl > Decimal::ZERO,
            "a short must profit as price falls"
        );
        assert!(report.final_equity > Decimal::from(100_000));
        assert_eq!(report.final_equity, Decimal::from(100_000) + trade.pnl);
        assert!(report.metrics.total_return_pct > Decimal::ZERO);
    }

    // Bars 10,10,12,15,17: same entry as above (Enter@idx2), but price then
    // RISES. Entry fills at idx3's open (=15). A 10% short stop off THIS
    // fill price (15*1.10=16.5) is breached by idx3's close(15)? no — but
    // the INTERPRETER's own stop (off its internally-tracked entry=12,
    // level=12*1.10=13.2) IS breached by idx3's close(15) -> StopLoss
    // decided at idx3, fills at idx4's open (=17, gapped through the
    // backtest's OWN 16.5 level). One short trade: entry=15, exit=17 —
    // covered MORE EXPENSIVE than the sale price: a loss, but bounded (not
    // unbounded/runaway).
    #[test]
    fn short_strategy_over_rising_bars_hits_its_stop_with_a_bounded_loss() {
        let spec = short_sma_spec(10.0);
        let any_spec = AnySpec::V2(spec);
        let bars = flat_bars(&[10, 10, 12, 15, 17]);
        let report = run_backtest(&any_spec, &bars, &frictionless_config()).unwrap();

        assert_eq!(report.trades.len(), 1);
        let trade = &report.trades[0];
        assert_eq!(trade.reason, spec_engine::ExitReason::StopLoss);
        assert_eq!(trade.entry_price, Decimal::from(15));
        assert_eq!(trade.exit_price, Decimal::from(17));
        assert!(trade.qty < Decimal::ZERO);
        assert_eq!(trade.qty, "-1666.66666667".parse::<Decimal>().unwrap());
        assert_eq!(
            trade.pnl,
            (trade.exit_price - trade.entry_price) * trade.qty
        );
        assert_eq!(trade.pnl, "-3333.33333334".parse::<Decimal>().unwrap());
        assert!(
            trade.pnl < Decimal::ZERO,
            "rising price against a short stops out at a loss"
        );
        // Bounded: the loss is a known, finite fraction of the ~25_000
        // notional the position sized to — not an unbounded runaway loss
        // from letting the strategy ride the rise indefinitely.
        assert!(trade.pnl.abs() < Decimal::from(25_000));
        assert_eq!(report.final_equity, Decimal::from(100_000) + trade.pnl);
    }

    fn run_short_falling_backtest() -> Report {
        let spec = short_sma_spec(20.0);
        let any_spec = AnySpec::V2(spec);
        let bars = flat_bars(&[10, 10, 12, 9, 7, 5, 3]);
        run_backtest(&any_spec, &bars, &frictionless_config()).unwrap()
    }

    #[test]
    fn running_a_short_backtest_twice_yields_byte_identical_json() {
        let json_a = run_short_falling_backtest().to_json().unwrap();
        let json_b = run_short_falling_backtest().to_json().unwrap();
        assert_eq!(json_a, json_b);
    }

    // Determinism (CLAUDE.md: "a spec must produce identical decisions in
    // backtest and live modes given identical input"): the backtester never
    // reimplements exit logic — `engine::run` only resolves the SAME
    // `spec_engine::StrategyEngine`'s Enter/Exit intents into fills at the
    // next bar's OHLC (T+1). This test drives a SECOND, independent
    // `StrategyEngine` directly over the identical bar sequence (the same
    // on_bar + self-consistent shadow-book pattern spec-engine's own
    // determinism tests use), and asserts the bars it decides Enter/Exit on
    // line up exactly with the bars the backtest's own trade log shows
    // fills landing on — proving the backtest's fills are driven by the
    // interpreter's decisions, not a parallel reimplementation of them.
    #[test]
    fn short_backtest_fills_land_exactly_on_the_bars_the_interpreter_itself_decided_to_act_on() {
        let spec = short_sma_spec(20.0);
        let any_spec = AnySpec::V2(spec);
        let closes = [10i64, 10, 12, 9, 7, 5, 3];
        let bars = flat_bars(&closes);
        let day_ns = 86_400_000_000_000i64;

        let mut reference_engine = spec_engine::StrategyEngine::from_any(&any_spec).unwrap();
        let mut shadow_positions: Vec<spec_engine::Position> = Vec::new();
        let mut decided_enter_at: Option<usize> = None;
        let mut decided_exit_at: Option<usize> = None;
        for (i, bar) in bars.iter().enumerate() {
            let ctx = spec_engine::EvalCtx {
                positions: &shadow_positions,
                working_orders: Some(&[]),
                equity: Decimal::from(100_000),
                day_start_equity: Decimal::from(100_000),
                peak_equity: Decimal::from(100_000),
                news: None,
                funding: None,
            };
            let intents = reference_engine.on_bar("AAPL.US", bar, &ctx);
            for intent in &intents {
                match intent {
                    spec_engine::Intent::Enter { symbol, .. } => {
                        decided_enter_at = Some(i);
                        shadow_positions.push(spec_engine::Position {
                            symbol: symbol.clone(),
                            qty: Decimal::ONE,
                            avg_price: bar.close,
                        });
                    }
                    spec_engine::Intent::Exit { symbol, .. } => {
                        decided_exit_at = Some(i);
                        shadow_positions.retain(|p| &p.symbol != symbol);
                    }
                    _ => {}
                }
            }
        }
        assert_eq!(
            decided_enter_at,
            Some(2),
            "Enter decided at bar idx2 (close=12)"
        );
        assert_eq!(
            decided_exit_at,
            Some(3),
            "Exit decided at bar idx3 (close=9, cross-below signal)"
        );

        let report = run_backtest(&any_spec, &bars, &frictionless_config()).unwrap();
        assert_eq!(report.trades.len(), 1);
        let trade = &report.trades[0];
        // T+1: a decision at bar N fills at bar N+1.
        assert_eq!(
            trade.entry_ts_ns,
            day_ns * (decided_enter_at.unwrap() as i64 + 1)
        );
        assert_eq!(
            trade.exit_ts_ns,
            day_ns * (decided_exit_at.unwrap() as i64 + 1)
        );
    }

    /// RsiThreshold(period=2, enter_below=30, exit_above=None) short spec:
    /// `exit_above: None` means the entry signal itself NEVER contributes an
    /// exit — isolating the exit path to stop/trailing/take-profit/time_stop
    /// only, so the trailing-stop mechanism can be tested in isolation
    /// (SmaCross's own exit-signal would otherwise fire on the very first
    /// down bar after entry, ending the position before a multi-bar low
    /// could develop — see `short_strategy_over_falling_bars...` above,
    /// where that's exactly what happens).
    fn short_rsi_trailing_spec() -> StrategySpecV2 {
        StrategySpecV2 {
            spec_version: "0.2".to_string(),
            id: "short-trailing-golden".to_string(),
            name: None,
            notes: None,
            kind: Kind::SignalBased(SignalBasedBody {
                side: SpecSide::Short,
                universe: Universe::Static(UniverseStatic {
                    asset_class: SpecAssetClass::UsEquity,
                    symbols: vec!["AAPL.US".to_string()],
                }),
                data: vec![DataFeed::Bars1m],
                signals: vec![SpecSignal::RsiThreshold {
                    id: "rsi".to_string(),
                    period: 2,
                    enter_below: 30.0,
                    exit_above: None,
                }],
                entry: Entry {
                    rule: EntryRule::AllSignals,
                    order_type: OrderType::Market,
                    limit_offset_bps: None,
                },
                exit: Exit {
                    stop_loss_pct: 50.0, // wide: never triggers, isolates the trailing-stop path
                    take_profit_pct: None,
                    trailing_stop_pct: Some(10.0),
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

    // Bars 100,95,90,85,80,75,70,78,80: RSI(2) warms up at idx2 (avg_gain=0,
    // avg_loss=5 -> RSI=0 < 30) -> Enter{side:Short} decided at idx2, fills
    // at idx3's open (=85). Price keeps falling through idx6 (=70),
    // extending the tracked running low to 70 (held across bars idx3..idx6
    // — four bars — with NO exit, proving the position survives multiple
    // bars, not a hand-set trailing_extreme). At idx7 (close=78) the
    // trailing level off that low (70*1.10=77) is breached -> TrailingStop
    // decided, fills at idx8's open (=80, gapped through the backtest's own
    // 70*1.10=77 level). Net: covered at 80, still BELOW the 85 entry — the
    // trailing stop locks in a partial profit as price rebounds off the low,
    // rather than giving all of it back.
    #[test]
    fn short_position_with_trailing_stop_exits_when_price_rises_off_the_running_low_held_across_multiple_bars(
    ) {
        let spec = short_rsi_trailing_spec();
        let any_spec = AnySpec::V2(spec);
        let bars = flat_bars(&[100, 95, 90, 85, 80, 75, 70, 78, 80]);
        let report = run_backtest(&any_spec, &bars, &frictionless_config()).unwrap();

        assert_eq!(report.trades.len(), 1);
        let trade = &report.trades[0];
        assert_eq!(trade.reason, spec_engine::ExitReason::TrailingStop);
        assert_eq!(trade.entry_price, Decimal::from(85));
        assert_eq!(trade.exit_price, Decimal::from(80));
        assert!(trade.qty < Decimal::ZERO);
        assert_eq!(trade.qty, "-294.11764706".parse::<Decimal>().unwrap());

        let day_ns = 86_400_000_000_000i64;
        assert_eq!(trade.entry_ts_ns, day_ns * 3);
        assert_eq!(trade.exit_ts_ns, day_ns * 8);
        assert!(
            trade.exit_ts_ns - trade.entry_ts_ns >= day_ns * 4,
            "the position must be held across multiple bars, not exit on the bar after entry"
        );

        assert_eq!(
            trade.pnl,
            (trade.exit_price - trade.entry_price) * trade.qty
        );
        assert_eq!(trade.pnl, "1470.58823530".parse::<Decimal>().unwrap());
        assert!(
            trade.pnl > Decimal::ZERO,
            "the trailing stop should still lock in a profit off the low"
        );
    }
}
