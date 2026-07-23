//! Spec loading + the live-only boot gates: (1) load+validate via
//! `contracts::spec::parse_any`, propagating any error as a fatal boot
//! failure (fail fast — a misconfigured bot must not run); (2) reject a
//! stopless `signal_based` spec at boot (principle #6).

use contracts::spec::{AnySpec, Kind, Timeframe};
use rust_decimal::Decimal;

/// The four fields the bot-runtime driver needs uniformly from either spec
/// version/kind — mirrors `tools/backtester/src/main.rs`'s `run_inputs`.
#[derive(Debug, Clone, PartialEq)]
pub struct SpecInputs {
    pub symbols: Vec<String>,
    pub timeframe: Timeframe,
    /// `Some` for `signal_based` (already boot-validated to be in (0,100) by
    /// `assert_live_safe`); `None` for DCA — DCA's `Buy` has no per-position
    /// stop (documented exception to principle #6).
    pub stop_loss_pct: Option<Decimal>,
    pub take_profit_pct: Option<Decimal>,
}

/// Boot-time live-safety gate (principle #6): a directional `signal_based`
/// spec must define a real broker stop. `contracts::spec::Exit::stop_loss_pct`
/// is already a mandatory, schema-required `f64` bounded to (0,100) by
/// `spec_engine::Interpreter::new` (which `StrategyEngine::from_any` already
/// calls) — so today this can never actually reject a schema-valid spec.
/// It exists anyway as bot-runtime's own explicit boundary check (defense in
/// depth: never depend silently on another crate's internal validation, and
/// future-proofing against a schema relaxation that makes the field
/// optional). `Kind::Dca` is exempt — its `Buy` intent is the documented
/// exception to principle #6 (design doc).
pub fn assert_live_safe(spec: &AnySpec) -> anyhow::Result<()> {
    let stop_loss_pct = match spec {
        AnySpec::V1(v1) => Some(v1.exit.stop_loss_pct),
        AnySpec::V2(v2) => match &v2.kind {
            Kind::SignalBased(body) => Some(body.exit.stop_loss_pct),
            Kind::Dca(_) => None,
        },
    };
    if let Some(pct) = stop_loss_pct {
        if !(pct > 0.0 && pct < 100.0) {
            anyhow::bail!(
                "live boot rejected: signal_based spec has no valid broker stop \
                 (exit.stop_loss_pct={pct}; must be in (0,100)) — principle #6 \
                 forbids an unstopped directional position live"
            );
        }
    }
    Ok(())
}

/// Extract the four fields `SpecInputs` needs, uniformly across version/kind.
pub fn spec_inputs(spec: &AnySpec) -> SpecInputs {
    fn symbols_of(u: &contracts::spec::Universe) -> Vec<String> {
        match u {
            contracts::spec::Universe::Static(s) => s.symbols.clone(),
            contracts::spec::Universe::Screen(_) => Vec::new(), // out of scope (design doc)
        }
    }
    match spec {
        AnySpec::V1(v1) => SpecInputs {
            symbols: symbols_of(&v1.universe),
            timeframe: v1.schedule.timeframe,
            stop_loss_pct: crate::config::decimal_from_f64(v1.exit.stop_loss_pct),
            take_profit_pct: v1
                .exit
                .take_profit_pct
                .and_then(crate::config::decimal_from_f64),
        },
        AnySpec::V2(v2) => match &v2.kind {
            Kind::SignalBased(body) => SpecInputs {
                symbols: symbols_of(&body.universe),
                timeframe: body.schedule.timeframe,
                stop_loss_pct: crate::config::decimal_from_f64(body.exit.stop_loss_pct),
                take_profit_pct: body
                    .exit
                    .take_profit_pct
                    .and_then(crate::config::decimal_from_f64),
            },
            Kind::Dca(dca) => SpecInputs {
                symbols: symbols_of(&dca.universe),
                timeframe: dca.schedule.timeframe,
                stop_loss_pct: None,
                take_profit_pct: dca
                    .take_profit_pct
                    .and_then(crate::config::decimal_from_f64),
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::spec::{
        DataFeed, Entry, EntryRule, Evaluate, Exit, OrderType, Risk, Schedule,
        Signal as SpecSignal, SignalBasedBody, Sizing, SpecAssetClass, SpecSide, StrategySpecV2,
        Universe, UniverseStatic,
    };

    fn signal_based_spec(stop_loss_pct: f64) -> AnySpec {
        AnySpec::V2(StrategySpecV2 {
            spec_version: "0.2".to_string(),
            id: "boot-test".to_string(),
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
                    stop_loss_pct,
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
                    timeframe: contracts::spec::Timeframe::D1,
                },
            }),
        })
    }

    fn dca_spec() -> AnySpec {
        AnySpec::V2(StrategySpecV2 {
            spec_version: "0.2".to_string(),
            id: "dca-boot-test".to_string(),
            name: None,
            notes: None,
            kind: Kind::Dca(contracts::spec::DcaSpec {
                universe: Universe::Static(UniverseStatic {
                    asset_class: SpecAssetClass::Crypto,
                    symbols: vec!["BTC-USD.X".to_string()],
                }),
                buy_amount: rust_decimal::Decimal::from(100),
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
                    timeframe: contracts::spec::Timeframe::D1,
                },
            }),
        })
    }

    #[test]
    fn a_valid_stop_passes_the_live_safety_gate() {
        assert!(assert_live_safe(&signal_based_spec(5.0)).is_ok());
    }

    #[test]
    fn a_sentinel_100_percent_stop_is_rejected_at_boot() {
        let err = assert_live_safe(&signal_based_spec(100.0)).unwrap_err();
        assert!(err.to_string().contains("no valid broker stop"));
    }

    #[test]
    fn a_zero_stop_is_rejected_at_boot() {
        assert!(assert_live_safe(&signal_based_spec(0.0)).is_err());
    }

    #[test]
    fn a_dca_spec_has_no_stop_requirement() {
        assert!(assert_live_safe(&dca_spec()).is_ok());
    }

    #[test]
    fn spec_inputs_extracts_symbols_timeframe_and_exit_thresholds() {
        let inputs = spec_inputs(&signal_based_spec(5.0));
        assert_eq!(inputs.symbols, vec!["AAPL.US".to_string()]);
        assert_eq!(inputs.timeframe, contracts::spec::Timeframe::D1);
        assert_eq!(inputs.stop_loss_pct, Some(rust_decimal::Decimal::new(5, 0)));
        assert_eq!(inputs.take_profit_pct, None);
    }

    #[test]
    fn spec_inputs_of_a_dca_spec_has_no_stop_loss_pct() {
        let inputs = spec_inputs(&dca_spec());
        assert_eq!(inputs.symbols, vec!["BTC-USD.X".to_string()]);
        assert_eq!(inputs.stop_loss_pct, None);
    }
}
