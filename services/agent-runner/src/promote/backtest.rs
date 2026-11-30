//! Backtest + fold: the ONE place that produces the authoritative
//! `PromotionReport` for a candidate spec. Recomputes geometry FRESH from
//! `spec` via `promotion::geometry::recompute` + `promotion::check::check`
//! rather than trusting slice P's `Candidate.gate` (`pipeline::run`'s
//! inline gate is geometry-only, computed before any backtest ran) — so the
//! folded report here is always self-consistent with the backtest that was
//! just run against it. Mirrors `tools/promote`'s own `run()` composition
//! (`tools/promote/src/main.rs`), driven from in-memory inputs instead of
//! CLI-parsed files.

use backtester::{run_backtest, BacktestConfig};
use contracts::spec::AnySpec;
use promotion::check::{self, BacktestThresholds, GateConfig};
use promotion::claims::StatedMetrics;
use promotion::geometry;
use promotion::report::{BacktestSummary, PromotionReport};

use crate::promote::PromoteError;

fn spec_id_of(spec: &AnySpec) -> String {
    match spec {
        AnySpec::V1(v1) => v1.id.clone(),
        AnySpec::V2(v2) => v2.id.clone(),
    }
}

/// Run the backtest over `spec`+`bars`, recompute geometry fresh, and fold
/// both into one `PromotionReport` — the single authoritative source for
/// the verdict. `version` is always `None` here (the spec has not been
/// registered yet); `promote::run::promote` fills it in once `register`
/// returns an id/version.
pub fn run_and_fold(
    spec: &AnySpec,
    claims: &StatedMetrics,
    bars: &[spec_engine::Bar],
    bt_cfg: &BacktestConfig,
    gate_cfg: &GateConfig,
) -> Result<PromotionReport, PromoteError> {
    let recomputed = geometry::recompute(spec);
    let gate = check::check(recomputed, Some(*claims), gate_cfg);

    let backtest_report =
        run_backtest(spec, bars, bt_cfg).map_err(|e| PromoteError::Backtest(e.to_string()))?;
    let bt = BacktestThresholds {
        sharpe: backtest_report.metrics.sharpe,
        max_drawdown_pct: backtest_report.metrics.max_drawdown_pct,
        num_trades: backtest_report.metrics.num_trades,
        total_return_pct: backtest_report.metrics.total_return_pct,
    };
    let gate = check::fold_backtest_gates(gate, &bt, gate_cfg);

    Ok(PromotionReport {
        spec_id: spec_id_of(spec),
        version: None,
        backtest: BacktestSummary {
            sharpe: backtest_report.metrics.sharpe,
            max_drawdown_pct: backtest_report.metrics.max_drawdown_pct,
            total_return_pct: backtest_report.metrics.total_return_pct,
            num_trades: backtest_report.metrics.num_trades,
            exits: map_exits(&backtest_report.metrics.exits),
        },
        gate,
    })
}

/// Map the backtester's tally onto the wire type. `crates/promotion` depends
/// on neither `tools/backtester` nor `spec-engine`, so the two structs are
/// separate by design and the caller bridges them — the same arrangement
/// `check::BacktestThresholds` uses. Field-by-field and therefore NOT
/// exhaustiveness-checked; the compile-time guard for a new `ExitReason`
/// variant is the `match` in `backtester::metrics::ExitCounts::tally`, which
/// fails to compile until the variant is handled.
fn map_exits(m: &backtester::metrics::ExitCounts) -> promotion::report::ExitCounts {
    promotion::report::ExitCounts {
        stop_loss: m.stop_loss,
        trailing_stop: m.trailing_stop,
        take_profit: m.take_profit,
        time_stop: m.time_stop,
        signal: m.signal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::spec::{
        DataFeed, Entry, EntryRule, Evaluate, Exit, OrderType, Risk, Schedule, Signal, Sizing,
        SpecAssetClass, StrategySpec, Timeframe, Universe, UniverseStatic,
    };
    use promotion::check::{Verdict, Violation};
    use rust_decimal::Decimal;

    /// stop=4%, take_profit=6% -> R:R = 1.5 (== the default floor, so it
    /// PASSES: `check_risk_reward_floor` only fails STRICTLY below).
    /// FixedFraction 25%, 5 max_positions -> max_loss=1.0% (<=5% ceiling),
    /// gross_exposure=1.25 == `max_gross_exposure` (not exceeding it).
    /// Kill switches 5/25 are in (0,100). Every geometry gate clears with
    /// `GateConfig::default()` — see the plan's "Load-bearing arithmetic".
    fn geometry_clean_spec(signals: Vec<Signal>) -> AnySpec {
        AnySpec::V1(StrategySpec {
            spec_version: "0.1".to_string(),
            id: "run-and-fold-test".to_string(),
            name: None,
            notes: None,
            universe: Universe::Static(UniverseStatic {
                asset_class: SpecAssetClass::UsEquity,
                symbols: vec!["AAPL.US".to_string()],
            }),
            data: vec![DataFeed::Bars1m],
            signals,
            entry: Entry {
                rule: EntryRule::AllSignals,
                order_type: OrderType::Market,
                limit_offset_bps: None,
            },
            exit: Exit {
                stop_loss_pct: 4.0,
                take_profit_pct: Some(6.0),
                trailing_stop_pct: None,
                time_stop_bars: None,
                atr: None,
            },
            sizing: Sizing::FixedFraction { position_pct: 25.0 },
            risk: Risk {
                max_positions: 5,
                max_gross_exposure: 1.25,
                daily_loss_kill_pct: 5.0,
                max_drawdown_kill_pct: 25.0,
                venue_deviation_max_bps: None,
            },
            schedule: Schedule {
                sessions: Default::default(),
                evaluate: Evaluate::OnBarClose,
                timeframe: Timeframe::D1,
            },
        })
    }

    fn claims_matching(rr: Decimal) -> StatedMetrics {
        StatedMetrics {
            risk_reward: Some(rr),
            expected_return_pct: None,
            max_loss_pct: None,
        }
    }

    fn bar(ts_ns: i64, price: &str) -> spec_engine::Bar {
        let p: Decimal = price.parse().unwrap();
        spec_engine::Bar {
            ts_ns,
            open: p,
            high: p,
            low: p,
            close: p,
            // Non-zero: a zero-volume bar is now "nothing traded" and
            // fills nothing (backtester's volume gate).
            volume: Decimal::ONE,
        }
    }

    const DAY_NS: i64 = 86_400_000_000_000;

    /// FLAT bars (every close identical): `SmaCross` never fires a
    /// cross-above (fast never exceeds slow), so the backtest opens zero
    /// positions — `num_trades = 0`, which the default `GateConfig`
    /// (`min_trades: 1`) fails. Geometry passes cleanly (see
    /// `geometry_clean_spec`'s doc comment); ONLY the backtest gate fails —
    /// this is the cardinal "geometry passes, backtest fails" case.
    fn flat_bars() -> Vec<spec_engine::Bar> {
        (0..5).map(|i| bar(i * DAY_NS, "10.0")).collect()
    }

    #[test]
    fn geometry_passes_but_zero_trades_fails_the_backtest_gate() {
        let spec = geometry_clean_spec(vec![Signal::SmaCross {
            id: "fast_slow".to_string(),
            fast: 2,
            slow: 3,
        }]);
        let claims = claims_matching(Decimal::new(15, 1));
        let bars = flat_bars();
        let bt_cfg = BacktestConfig {
            capital: Decimal::from(100_000),
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
            extended_slippage_bps: Decimal::ZERO,
            equity_fee_bps: None,
            equity_slippage_bps: None,
        };

        let report = run_and_fold(&spec, &claims, &bars, &bt_cfg, &GateConfig::default()).unwrap();

        assert_eq!(report.backtest.num_trades, 0);
        assert!(
            report.gate.violations.iter().all(|v| !matches!(
                v,
                Violation::RiskRewardBelowMin { .. }
                    | Violation::MaxLossAboveCeiling { .. }
                    | Violation::GrossExposureExceedsCap { .. }
                    | Violation::KillSwitchOutOfBounds { .. }
            )),
            "geometry must have no violations: {:?}",
            report.gate.violations
        );
        assert!(report
            .gate
            .violations
            .iter()
            .any(|v| matches!(v, Violation::TooFewTrades { enforce: true, .. })));
        assert_eq!(report.gate.verdict, Verdict::Fail);
    }

    /// SmaCross(2,3) cross-above/exit fixture (adapted from
    /// `tools/promote`'s own golden bars,
    /// `tools/promote/src/main.rs::GOLDEN_BARS_NDJSON`): closes
    /// 12,10,10,12,11.4,13 seed a "below" state at bar 3, cross above at
    /// bar 4, Enter fills at bar 5's open=11.4; that bar's close hits the
    /// spec's 4% stop off entry-level=12 (11.4 <= 12*0.96=11.52), so
    /// Exit(StopLoss) is queued and fills at bar 6's open=13 — ONE
    /// completed round trip, `num_trades = 1`.
    fn one_trade_bars() -> Vec<spec_engine::Bar> {
        [
            (0, "12.0"),
            (DAY_NS, "10.0"),
            (2 * DAY_NS, "10.0"),
            (3 * DAY_NS, "12.0"),
            (4 * DAY_NS, "11.4"),
            (5 * DAY_NS, "13.0"),
        ]
        .into_iter()
        .map(|(ts, price)| bar(ts, price))
        .collect()
    }

    #[test]
    fn a_healthy_backtest_with_matching_claims_passes_both_gates() {
        let spec = geometry_clean_spec(vec![Signal::SmaCross {
            id: "fast_slow".to_string(),
            fast: 2,
            slow: 3,
        }]);
        let claims = claims_matching(Decimal::new(15, 1));
        let bars = one_trade_bars();
        let bt_cfg = BacktestConfig {
            capital: Decimal::from(100_000),
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
            extended_slippage_bps: Decimal::ZERO,
            equity_fee_bps: None,
            equity_slippage_bps: None,
        };

        let report = run_and_fold(&spec, &claims, &bars, &bt_cfg, &GateConfig::default()).unwrap();

        // Real measured values from this fixture (captured from an actual
        // `cargo test -- --nocapture` run, not hand-derived): one
        // profitable round trip, no drawdown (equity never dips below its
        // starting level before the trade closes), sharpe ~9.55 (annualized
        // off a 6-bar, D1-spaced curve with one large up-move — a small
        // sample, not a claim about a real strategy).
        assert_eq!(report.backtest.num_trades, 1);
        assert_eq!(report.backtest.max_drawdown_pct, Decimal::ZERO);
        assert_eq!(
            report.backtest.total_return_pct,
            "3.50877192982400".parse::<Decimal>().unwrap()
        );
        assert_eq!(
            report.backtest.sharpe,
            "9.552486587271400089584148285".parse::<Decimal>().unwrap()
        );
        assert!(
            report.gate.violations.is_empty(),
            "expected a fully clean report, got: {:?}",
            report.gate.violations
        );
        assert_eq!(report.gate.verdict, Verdict::Pass);
    }

    #[test]
    fn run_and_fold_is_deterministic() {
        let spec = geometry_clean_spec(vec![Signal::SmaCross {
            id: "fast_slow".to_string(),
            fast: 2,
            slow: 3,
        }]);
        let claims = claims_matching(Decimal::new(15, 1));
        let bars = flat_bars();
        let bt_cfg = BacktestConfig {
            capital: Decimal::from(100_000),
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
            extended_slippage_bps: Decimal::ZERO,
            equity_fee_bps: None,
            equity_slippage_bps: None,
        };

        let a = run_and_fold(&spec, &claims, &bars, &bt_cfg, &GateConfig::default()).unwrap();
        let b = run_and_fold(&spec, &claims, &bars, &bt_cfg, &GateConfig::default()).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn multi_symbol_universe_is_a_backtest_error_not_a_panic() {
        let mut spec = geometry_clean_spec(vec![Signal::SmaCross {
            id: "fast_slow".to_string(),
            fast: 2,
            slow: 3,
        }]);
        if let AnySpec::V1(ref mut s) = spec {
            if let Universe::Static(ref mut u) = s.universe {
                u.symbols.push("MSFT.US".to_string());
            }
        }
        let claims = claims_matching(Decimal::new(15, 1));
        let bt_cfg = BacktestConfig {
            capital: Decimal::from(100_000),
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
            extended_slippage_bps: Decimal::ZERO,
            equity_fee_bps: None,
            equity_slippage_bps: None,
        };

        let err = run_and_fold(
            &spec,
            &claims,
            &flat_bars(),
            &bt_cfg,
            &GateConfig::default(),
        )
        .unwrap_err();
        assert!(matches!(err, PromoteError::Backtest(_)));
    }
}
