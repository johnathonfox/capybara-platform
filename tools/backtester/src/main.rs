//! CLI over spec-engine, driven over historical bars. Same interpreter as
//! live — that is the point. Phase 3, Slice J.

mod bars;
mod engine;
mod fills;
mod metrics;
mod portfolio;
mod report;

use std::path::PathBuf;

use clap::Parser;
use contracts::spec::{AnySpec, Exit, Kind, Timeframe, Universe};
use rust_decimal::Decimal;
use spec_engine::StrategyEngine;

use crate::bars::{BarSource, NdjsonBarSource};

/// Drives `spec_engine::StrategyEngine` over historical bars, offline — simulates
/// fills/portfolio/equity for a strategy spec (either kind) and writes a JSON
/// report. Never touches the broker order path.
#[derive(Parser, Debug)]
#[command(name = "backtester")]
struct Cli {
    /// Path to a validated strategy spec JSON file.
    #[arg(long)]
    spec: PathBuf,
    /// Path to an NDJSON file of 1m bars (one JSON object per line).
    #[arg(long)]
    bars: PathBuf,
    /// Starting capital, e.g. `100000`.
    #[arg(long)]
    capital: Decimal,
    /// Fee, in basis points of fill notional, charged on every fill.
    #[arg(long, default_value = "0")]
    fee_bps: Decimal,
    /// Slippage, in basis points, applied adversely to every fill.
    #[arg(long, default_value = "0")]
    slippage_bps: Decimal,
    /// Where to write the JSON report; stdout if omitted.
    #[arg(long)]
    out: Option<PathBuf>,
}

/// What `run_inputs` extracts per kind: the fields `main()` needs regardless of
/// which spec variant it parsed.
struct RunInputs<'a> {
    id: &'a str,
    universe: &'a Universe,
    timeframe: Timeframe,
    exit_for_fills: Exit,
}

/// Extract the four things `main()` needs uniformly from either spec version/kind.
/// The `dca` arm's `exit_for_fills` is a synthetic `Exit` — see this plan's Task 6
/// design note on why the sentinel `stop_loss_pct` is safe (DCA never emits
/// StopLoss/TrailingStop/TimeStop).
fn run_inputs(any_spec: &AnySpec) -> RunInputs<'_> {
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
                },
            },
        },
    }
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    let spec_json = std::fs::read_to_string(&cli.spec)
        .map_err(|e| anyhow::anyhow!("reading spec {}: {e}", cli.spec.display()))?;
    let any_spec =
        contracts::spec::parse_any(&spec_json).map_err(|e| anyhow::anyhow!("invalid spec: {e}"))?;
    let mut engine = StrategyEngine::from_any(&any_spec)
        .map_err(|e| anyhow::anyhow!("invalid spec (engine): {e}"))?;

    let inputs = run_inputs(&any_spec);
    let symbol = resolve_single_symbol(inputs.universe)?;

    let source = NdjsonBarSource::new(&cli.bars);
    let raw_bars = source
        .bars()
        .map_err(|e| anyhow::anyhow!("reading bars {}: {e}", cli.bars.display()))?;
    let rolled = spec_engine::timeframe::roll_up(&raw_bars, inputs.timeframe);

    let config = fills::FillConfig {
        fee_bps: cli.fee_bps,
        slippage_bps: cli.slippage_bps,
    };
    let output = engine::run(
        &mut engine,
        &inputs.exit_for_fills,
        &symbol,
        &rolled,
        cli.capital,
        &config,
    );
    let report = report::Report::from_output(inputs.id, cli.capital, output);
    let json = report
        .to_json()
        .map_err(|e| anyhow::anyhow!("serializing report: {e}"))?;

    match cli.out {
        Some(path) => std::fs::write(&path, json)
            .map_err(|e| anyhow::anyhow!("writing report {}: {e}", path.display()))?,
        None => println!("{json}"),
    }
    Ok(())
}

/// v1 backtests are single-symbol: a `Universe::Static` with exactly one symbol.
/// `Universe::Screen` resolution and multi-symbol runs are out of scope.
fn resolve_single_symbol(universe: &Universe) -> anyhow::Result<String> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::spec::{
        DataFeed, Entry, EntryRule, Evaluate, OrderType, Risk, Schedule, Signal as SpecSignal,
        Sizing, SpecAssetClass, StrategySpec, UniverseStatic,
    };

    /// SmaCross(1,2), 5% stop, FixedFraction 25%, D1 — built directly
    /// against `contracts::spec` (spec-engine's own private test helper of
    /// the same shape isn't exported).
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
        "{\"ts_ns\":0,\"open\":\"10.0\",\"high\":\"10.0\",\"low\":\"10.0\",\"close\":\"10.0\",\"volume\":\"0\"}\n",
        "{\"ts_ns\":86400000000000,\"open\":\"10.0\",\"high\":\"10.0\",\"low\":\"10.0\",\"close\":\"10.0\",\"volume\":\"0\"}\n",
        "{\"ts_ns\":172800000000000,\"open\":\"12.0\",\"high\":\"12.0\",\"low\":\"12.0\",\"close\":\"12.0\",\"volume\":\"0\"}\n",
        "{\"ts_ns\":259200000000000,\"open\":\"11.4\",\"high\":\"11.4\",\"low\":\"11.4\",\"close\":\"11.4\",\"volume\":\"0\"}\n",
        "{\"ts_ns\":345600000000000,\"open\":\"13.0\",\"high\":\"13.0\",\"low\":\"13.0\",\"close\":\"13.0\",\"volume\":\"0\"}\n",
        "{\"ts_ns\":432000000000000,\"open\":\"20.0\",\"high\":\"20.0\",\"low\":\"20.0\",\"close\":\"20.0\",\"volume\":\"0\"}\n",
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
        let config = fills::FillConfig {
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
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
                evaluate: Evaluate::OnBarClose,
                timeframe: Timeframe::D1,
            },
        }
    }

    // 4 flat daily bars, opens 100,100,300,150 — chosen so every accumulate-merge
    // lands on an exact (non-repeating) Decimal; see the plan's Task 7 fixture note.
    const DCA_GOLDEN_BARS_NDJSON: &str = concat!(
        "{\"ts_ns\":0,\"open\":\"100.0\",\"high\":\"100.0\",\"low\":\"100.0\",\"close\":\"100.0\",\"volume\":\"0\"}\n",
        "{\"ts_ns\":86400000000000,\"open\":\"100.0\",\"high\":\"100.0\",\"low\":\"100.0\",\"close\":\"100.0\",\"volume\":\"0\"}\n",
        "{\"ts_ns\":172800000000000,\"open\":\"300.0\",\"high\":\"300.0\",\"low\":\"300.0\",\"close\":\"300.0\",\"volume\":\"0\"}\n",
        "{\"ts_ns\":259200000000000,\"open\":\"150.0\",\"high\":\"150.0\",\"low\":\"150.0\",\"close\":\"150.0\",\"volume\":\"0\"}\n",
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
        };
        let config = fills::FillConfig {
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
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
}
