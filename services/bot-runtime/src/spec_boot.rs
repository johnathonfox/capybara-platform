//! Spec loading + the live-only boot gates: (1) load+validate via
//! `contracts::spec::parse_any`, propagating any error as a fatal boot
//! failure (fail fast — a misconfigured bot must not run); (2) reject a
//! stopless `signal_based` spec at boot (principle #6).

use contracts::spec::{AnySpec, Kind, Timeframe};
use rust_decimal::Decimal;

use crate::sink::Protection;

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
    /// How this spec's entries will be protected at the broker — decided by the
    /// universe's asset class, because Alpaca decides it for us. See
    /// [`crypto_protection`].
    pub protection: Protection,
    /// The universe's asset class, kept so the live loop can restrict equity
    /// specs to the regular session — the same restriction the promotion gate
    /// backtested them under. `None` for a universe with no single class
    /// (screen-based), which takes the unrestricted path.
    pub asset_class: Option<contracts::spec::SpecAssetClass>,
    /// Which sessions the spec asked for, from its own `schedule.sessions`.
    /// `None` for a universe with no single US-equity class (crypto, screens).
    /// Read here so the live loop acts on exactly the bars the promotion gate
    /// judged the spec on — `AnySpec::equity_sessions` is the single reading.
    pub sessions: Option<contracts::spec::Sessions>,
}

/// The universe's asset class, or `None` when the universe does not name one.
pub fn spec_asset_class(spec: &AnySpec) -> Option<contracts::spec::SpecAssetClass> {
    match spec {
        AnySpec::V1(v1) => universe_asset_class(&v1.universe),
        AnySpec::V2(v2) => match &v2.kind {
            Kind::Dca(d) => universe_asset_class(&d.universe),
            Kind::SignalBased(body) => universe_asset_class(&body.universe),
        },
    }
}

/// How a spec's entries can be protected at the broker.
///
/// Measured against Alpaca paper on 2026-08-04, not inferred from docs:
///
/// | asset class | attached bracket | standalone `stop` | standalone `stop_limit` |
/// |---|---|---|---|
/// | crypto | refused (`not allowed for advanced order_class`) | refused (`invalid order type for crypto order`) | accepted |
/// | equity, fractional | refused (`fractional orders must be simple`) | accepted | accepted |
/// | equity, whole share | **accepted** | accepted | accepted |
///
/// A whole-share equity entry therefore carries both protective legs
/// ATOMICALLY with the entry — there is no window in which the position exists
/// unguarded. Crypto cannot: its only broker-held stop is a separate
/// `stop_limit` placed AFTER the fill.
///
/// This used to be a boot REFUSAL, because core-api had no fill-triggered path
/// and booting would have meant opening positions the broker would not protect.
/// R-BL9 built that path (`core_api::submit::protect`: a fill trigger on the
/// OMS loop plus a sweep as backstop), so a crypto spec now boots and its
/// entries carry the stop level as metadata instead of as an order leg. The
/// window between fill and placement is the residual cost, and it is
/// core-api's to close, not something this gate can hide.
pub fn crypto_protection(spec: &AnySpec) -> Protection {
    let asset_class = match spec {
        AnySpec::V1(v1) => universe_asset_class(&v1.universe),
        AnySpec::V2(v2) => match &v2.kind {
            // DCA emits `Buy` -- a simple order with no protection at all, the
            // documented pre-existing exception to principle #6. It has no stop
            // to place, so the distinction is moot for it.
            Kind::Dca(_) => return Protection::Attached,
            Kind::SignalBased(body) => universe_asset_class(&body.universe),
        },
    };
    match asset_class {
        Some(contracts::spec::SpecAssetClass::Crypto) => Protection::PostFill,
        // Equity, and the Screen case that yields no symbols anyway. Attached
        // is the conservative default: it is the shape with no unguarded
        // window, and the one an unknown asset class is safest assuming.
        _ => Protection::Attached,
    }
}

fn universe_asset_class(u: &contracts::spec::Universe) -> Option<contracts::spec::SpecAssetClass> {
    match u {
        contracts::spec::Universe::Static(s) => Some(s.asset_class),
        // Screen universes are out of scope for the live driver (design doc);
        // `spec_inputs` already yields no symbols for them, so nothing trades.
        contracts::spec::Universe::Screen(_) => None,
    }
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
            protection: crypto_protection(spec),
            asset_class: spec_asset_class(spec),
            sessions: spec.equity_sessions(),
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
                protection: crypto_protection(spec),
                asset_class: spec_asset_class(spec),
                sessions: spec.equity_sessions(),
            },
            Kind::Dca(dca) => SpecInputs {
                symbols: symbols_of(&dca.universe),
                timeframe: dca.schedule.timeframe,
                stop_loss_pct: None,
                take_profit_pct: dca
                    .take_profit_pct
                    .and_then(crate::config::decimal_from_f64),
                protection: crypto_protection(spec),
                asset_class: spec_asset_class(spec),
                sessions: spec.equity_sessions(),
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
                    timeframe: contracts::spec::Timeframe::D1,
                },
            }),
        })
    }

    /// The same spec, universe switched to crypto.
    fn crypto_signal_based_spec() -> AnySpec {
        let mut spec = signal_based_spec(5.0);
        if let AnySpec::V2(v2) = &mut spec {
            if let Kind::SignalBased(body) = &mut v2.kind {
                body.universe = Universe::Static(UniverseStatic {
                    asset_class: SpecAssetClass::Crypto,
                    symbols: vec!["BTC-USD.X".to_string()],
                });
            }
        }
        spec
    }

    /// A crypto `signal_based` spec must NOT boot, even with a perfectly valid
    /// stop percentage.
    ///
    /// Crypto now boots AND routes to post-fill protection.
    ///
    /// This assertion has been inverted twice, and both inversions were earned:
    /// boot was refused first because nothing could protect a crypto position
    /// (R-BL9), then still refused because nothing could *exit* one (R-BL10).
    /// Both are built and proven live, so it boots.
    ///
    /// Asserted as a pair on purpose. `Attached` for crypto sends bracket legs
    /// Alpaca refuses outright and nothing trades; a reinstated gate silently
    /// stops crypto trading again.
    #[test]
    fn a_crypto_signal_based_spec_boots_and_uses_post_fill_protection() {
        let spec = crypto_signal_based_spec();
        assert!(
            assert_live_safe(&spec).is_ok(),
            "crypto can be protected (R-BL9) and exited (R-BL10)"
        );
        assert_eq!(crypto_protection(&spec), Protection::PostFill);
        assert_eq!(spec_inputs(&spec).protection, Protection::PostFill);
    }

    /// Equity is untouched: an attached bracket has no unguarded window at all,
    /// so it stays the shape whenever the broker allows it.
    #[test]
    fn an_equity_signal_based_spec_still_boots_with_an_attached_bracket() {
        let spec = signal_based_spec(5.0);
        assert!(assert_live_safe(&spec).is_ok());
        assert_eq!(crypto_protection(&spec), Protection::Attached);
        assert_eq!(spec_inputs(&spec).protection, Protection::Attached);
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
                    sessions: Default::default(),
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
