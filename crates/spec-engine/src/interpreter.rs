//! `Interpreter::new()` is the cross-field validation gate; `on_bar()` is
//! the per-symbol, per-bar orchestration of indicators -> signals -> entry/
//! exit/risk -> `Intent`s. See the design doc's "Interpretation logic"
//! section for the exact per-bar flow this implements.

use std::collections::HashMap;

use contracts::spec::StrategySpec;
use rust_decimal::Decimal;

use crate::exit::{evaluate_exit, ExitParams, PositionTrack};
use crate::indicators::RealizedVol;
use crate::risk::{can_open_position, check_kill_switches, existing_gross_exposure, RiskParams};
use crate::signals::{combine, Signal, SignalConfig};
use crate::sizing::{target_fraction, SizingParams};
use crate::{Bar, EngineError, EvalCtx, Intent, Side};

/// `Sizing::VolTarget` in `contracts::spec` carries no lookback field (plan
/// assumption #2) — this is spec-engine's own fixed choice for
/// `RealizedVol`'s window.
const REALIZED_VOL_LOOKBACK_BARS: usize = 20;

struct SymbolState {
    signals: Vec<Box<dyn Signal>>,
    realized_vol: Option<RealizedVol>,
    position_track: Option<PositionTrack>,
}

/// THE strategy-spec interpreter. See the crate's top-level docs.
pub struct Interpreter {
    signal_configs: Vec<SignalConfig>,
    entry_rule: contracts::spec::EntryRule,
    sizing: SizingParams,
    exit_params: ExitParams,
    risk_params: RiskParams,
    uses_vol_target: bool,
    symbols: HashMap<String, SymbolState>,
}

impl Interpreter {
    /// Cross-field validation happens here (sma fast < slow, exit-threshold
    /// consistency, at least one signal, `max_positions > 0`) — the
    /// semantics `contracts::spec` deliberately left out. `f64` spec params
    /// are converted to `Decimal` exactly once, here. Never panics.
    pub fn new(spec: &StrategySpec) -> Result<Self, EngineError> {
        if spec.signals.is_empty() {
            return Err(EngineError::InvalidSpec(
                "spec must declare at least one signal".into(),
            ));
        }
        let signal_configs: Vec<SignalConfig> = spec
            .signals
            .iter()
            .map(SignalConfig::from_spec)
            .collect::<Result<_, _>>()?;

        let exit_params = ExitParams {
            stop_loss_pct: crate::f64_to_decimal("exit.stop_loss_pct", spec.exit.stop_loss_pct)?,
            take_profit_pct: spec
                .exit
                .take_profit_pct
                .map(|v| crate::f64_to_decimal("exit.take_profit_pct", v))
                .transpose()?,
            trailing_stop_pct: spec
                .exit
                .trailing_stop_pct
                .map(|v| crate::f64_to_decimal("exit.trailing_stop_pct", v))
                .transpose()?,
            time_stop_bars: spec.exit.time_stop_bars,
        };
        let hundred = Decimal::from(100);
        if exit_params.stop_loss_pct <= Decimal::ZERO || exit_params.stop_loss_pct >= hundred {
            return Err(EngineError::InvalidSpec(format!(
                "exit.stop_loss_pct must be in (0, 100), got {}",
                spec.exit.stop_loss_pct
            )));
        }
        if let Some(tp) = exit_params.take_profit_pct {
            if tp <= Decimal::ZERO {
                return Err(EngineError::InvalidSpec(
                    "exit.take_profit_pct must be positive".into(),
                ));
            }
        }
        if let Some(tr) = exit_params.trailing_stop_pct {
            if tr <= Decimal::ZERO || tr >= hundred {
                return Err(EngineError::InvalidSpec(
                    "exit.trailing_stop_pct must be in (0, 100)".into(),
                ));
            }
        }

        let sizing = SizingParams::from_spec(&spec.sizing)?;

        if spec.risk.max_positions == 0 {
            return Err(EngineError::InvalidSpec(
                "risk.max_positions must be > 0".into(),
            ));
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

        let uses_vol_target = matches!(sizing, SizingParams::VolTarget { .. });

        Ok(Self {
            signal_configs,
            entry_rule: spec.entry.rule,
            sizing,
            exit_params,
            risk_params,
            uses_vol_target,
            symbols: HashMap::new(),
        })
    }

    /// Feed one symbol's closed timeframe-bar. Returns the intents this
    /// close produces (possibly empty). Pure w.r.t. inputs; deterministic.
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

        let uses_vol_target = self.uses_vol_target;
        let signal_configs = &self.signal_configs;
        let state = self
            .symbols
            .entry(symbol.to_string())
            .or_insert_with(|| SymbolState {
                signals: signal_configs.iter().map(SignalConfig::build).collect(),
                realized_vol: if uses_vol_target {
                    Some(RealizedVol::new(REALIZED_VOL_LOOKBACK_BARS))
                } else {
                    None
                },
                position_track: None,
            });

        let ctx_has_position = ctx.positions.iter().any(|p| p.symbol == symbol);
        if !ctx_has_position && state.position_track.is_some() {
            state.position_track = None;
        }

        let realized_vol_pct = match state.realized_vol.as_mut() {
            Some(rv) => rv.update(bar.close, bar.ts_ns),
            None => None,
        };

        let mut entry_flags = Vec::with_capacity(state.signals.len());
        let mut exit_flags = Vec::with_capacity(state.signals.len());
        for signal in state.signals.iter_mut() {
            let s = signal.update(bar, ctx);
            entry_flags.push(s.entry);
            exit_flags.push(s.exit);
        }
        let combined_entry = combine(self.entry_rule, &entry_flags);
        let combined_exit = combine(self.entry_rule, &exit_flags);

        match state.position_track.as_mut() {
            Some(track) => {
                track.bars_held += 1;
                track.trailing_high = track.trailing_high.max(bar.close);
                if let Some(reason) = evaluate_exit(&self.exit_params, track, bar, combined_exit) {
                    intents.push(Intent::Exit {
                        symbol: symbol.to_string(),
                        reason,
                    });
                    state.position_track = None;
                }
            }
            None => {
                if combined_entry {
                    if let Some(fraction) = target_fraction(&self.sizing, realized_vol_pct) {
                        let exposure = existing_gross_exposure(ctx.positions, ctx.equity);
                        let open_count = ctx.positions.len() as u32;
                        if can_open_position(&self.risk_params, open_count, exposure, fraction) {
                            intents.push(Intent::Enter {
                                symbol: symbol.to_string(),
                                side: Side::Long,
                                target_fraction: fraction,
                            });
                            state.position_track = Some(PositionTrack {
                                entry_price: bar.close,
                                bars_held: 0,
                                trailing_high: bar.close,
                            });
                        }
                    }
                }
            }
        }

        intents
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ExitReason, Position};
    use contracts::spec::{
        DataFeed, Entry, EntryRule, Evaluate, Exit, OrderType, Risk, Schedule,
        Signal as SpecSignal, Sizing, SpecAssetClass, Timeframe, Universe, UniverseStatic,
    };

    /// Single SmaCross(1,2) signal, 5% stop, FixedFraction 25% sizing —
    /// deliberately minimal so hand-computed test sequences stay tractable.
    fn sample_spec() -> StrategySpec {
        StrategySpec {
            spec_version: "0.1".to_string(),
            id: "test-sma-cross".to_string(),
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

    fn bar(close: i64, ts_ns: i64) -> Bar {
        let d = Decimal::from(close);
        Bar {
            open: d,
            high: d,
            low: d,
            close: d,
            volume: Decimal::ZERO,
            ts_ns,
        }
    }

    fn healthy_ctx(positions: &[Position]) -> EvalCtx<'_> {
        EvalCtx {
            positions,
            equity: Decimal::from(100_000),
            day_start_equity: Decimal::from(100_000),
            peak_equity: Decimal::from(100_000),
            news: None,
            funding: None,
        }
    }

    #[test]
    fn new_rejects_a_spec_with_no_signals() {
        let mut spec = sample_spec();
        spec.signals.clear();
        assert!(Interpreter::new(&spec).is_err());
    }

    #[test]
    fn new_rejects_an_out_of_range_stop_loss_pct() {
        let mut spec = sample_spec();
        spec.exit.stop_loss_pct = 150.0;
        assert!(Interpreter::new(&spec).is_err());
    }

    // Bars: 10,10,12,11.4 (day-spaced). fast=1/slow=2 SmaCross crosses above
    // at bar3 (Enter@12, 0.25 fraction) and bar4 hits both the 5% stop
    // (level=11.4) and a simultaneous signal-exit — stop wins (StopLoss).
    #[test]
    fn full_cycle_entry_then_stop_loss_exit_with_priority_over_a_signal_exit() {
        let spec = sample_spec();
        let mut interp = Interpreter::new(&spec).unwrap();
        let no_positions: Vec<Position> = Vec::new();
        let day_ns = 86_400_000_000_000i64;

        let i1 = interp.on_bar("AAPL.US", &bar(10, 0), &healthy_ctx(&no_positions));
        assert_eq!(i1, vec![]);

        let i2 = interp.on_bar("AAPL.US", &bar(10, day_ns), &healthy_ctx(&no_positions));
        assert_eq!(i2, vec![]);

        let i3 = interp.on_bar("AAPL.US", &bar(12, day_ns * 2), &healthy_ctx(&no_positions));
        assert_eq!(
            i3,
            vec![Intent::Enter {
                symbol: "AAPL.US".to_string(),
                side: Side::Long,
                target_fraction: Decimal::new(25, 2),
            }]
        );

        // Interpreter now believes it holds AAPL.US; feed a matching
        // ctx.positions so reconciliation doesn't reset tracking. Close is
        // exactly 11.4 (the 5% stop level off entry@12) via Decimal::new,
        // not the integer-close bar() helper.
        let held = vec![Position {
            symbol: "AAPL.US".to_string(),
            qty: Decimal::from(1),
            avg_price: Decimal::from(12),
        }];
        let mut b4 = bar(0, day_ns * 3);
        b4.close = Decimal::new(114, 1);
        let i4 = interp.on_bar("AAPL.US", &b4, &healthy_ctx(&held));
        assert_eq!(
            i4,
            vec![Intent::Exit {
                symbol: "AAPL.US".to_string(),
                reason: ExitReason::StopLoss
            }]
        );
    }
}
