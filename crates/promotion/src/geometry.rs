//! Recompute derived risk/reward metrics straight from a strategy spec's
//! geometry — never from a model's stated claim (LESSONS `48cef61` /
//! DECISIONS ADR-16: "never trust model-stated numbers"). Pure, deterministic,
//! all `Decimal`; no IO.

use contracts::spec::{AnySpec, AtrExit, DcaSpec, Kind, Risk, Sizing};
use rust_decimal::prelude::FromPrimitive;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// Every derived metric this crate recomputes from a spec's geometry. `None`
/// fields are honest "not applicable" markers, not zeros — a stop-only spec's
/// `risk_reward` is `None` ("no fixed target"), and DCA's
/// `max_loss_per_position_pct`/`gross_exposure_fraction` are `None` (DCA has
/// no per-position stop and no equity-fraction sizing to compare against
/// `Risk.max_gross_exposure` — see `dca_exposure_usd` for its own dollar-based
/// exposure instead).
/// `Deserialize` is additive and deliberate, for the same reason
/// [`crate::report::BacktestSummary`] has it: **core-api reads promotion
/// reports it never wrote in-process.** It needs to decode a submitted
/// `recomputed` block in order to compare it against its own recompute of the
/// stored spec (R-BL4) — the check that makes a fabricated report detectable.
/// This does not change the `Serialize` wire shape locked by the golden test.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RecomputedMetrics {
    /// `take_profit_pct / stop_loss_pct` (nearest-target reward:risk). `None`
    /// when the spec has no `take_profit_pct` (a stop-only spec has no fixed
    /// target) or the spec kind is DCA (no per-position stop at all).
    ///
    /// With `exit.atr` (D2) the legs depend on the ATR at entry, so this is the
    /// LOWEST ratio any ATR can produce — see [`atr_risk_reward_floor`].
    pub risk_reward: Option<Decimal>,
    /// `stop_loss_pct × position_fraction` — the fraction of total equity a
    /// single stopped-out position can lose. `None` for DCA (no stop).
    pub max_loss_per_position_pct: Option<Decimal>,
    /// `position_fraction × Risk.max_positions` — total equity fraction if
    /// every allowed position were open at once. `None` for DCA (sizing is
    /// dollar-based, not an equity fraction — see `dca_exposure_usd`).
    pub gross_exposure_fraction: Option<Decimal>,
    /// `Risk.max_gross_exposure`, carried through unchanged (both kinds share
    /// the same `Risk` struct) so `check` can gate the recomputed exposure
    /// against the spec's OWN declared cap, not an external threshold.
    pub max_gross_exposure_cap: Decimal,
    /// `Risk.daily_loss_kill_pct`, carried through for kill-switch bounds gating.
    pub daily_loss_kill_pct: Decimal,
    /// `Risk.max_drawdown_kill_pct`, carried through for kill-switch bounds gating.
    pub max_drawdown_kill_pct: Decimal,
    /// DCA-only: the capped total notional exposure in dollars — `max_invested`
    /// if set, else `buy_amount * max_buys` if `max_buys` is set, else `None`
    /// (uncapped: a documented v1 exception, no dollar ceiling to gate on).
    /// `None` for signal_based specs (not applicable).
    pub dca_exposure_usd: Option<Decimal>,
}

/// `f64` spec params convert to `Decimal` at the boundary here (cardinal
/// principle: "money is never a float"). Deliberately `Decimal::from_f64`
/// (the shortest-round-trip conversion), NOT `from_f64_retain` —
/// spec-engine/backtester use `from_f64_retain` for internal fill-price
/// arithmetic where exactness-to-the-input-bits matters, but this crate's
/// output feeds human-facing promotion reports and stated-vs-recomputed
/// tolerance comparisons, where `from_f64_retain`'s full-binary-precision
/// noise (e.g. `5.48_f64` retains as `5.480000000000000426325641455`) would
/// corrupt an otherwise-exact comparison. A non-finite `f64` (NaN/Infinity)
/// cannot actually arise here: `serde_json` cannot represent either, so every
/// spec field that reaches this function already round-tripped through JSON.
fn f64_to_decimal(value: f64) -> Decimal {
    Decimal::from_f64(value).unwrap_or(Decimal::ZERO)
}

/// `Sizing::FixedFraction.position_pct` or `Sizing::VolTarget.max_position_pct`,
/// as a fraction (0..1, not a percent number).
fn position_fraction(sizing: &Sizing) -> Decimal {
    let pct = match sizing {
        Sizing::FixedFraction { position_pct } => *position_pct,
        Sizing::VolTarget {
            max_position_pct, ..
        } => *max_position_pct,
    };
    f64_to_decimal(pct) / Decimal::from(100)
}

/// Recompute every derived metric for the signal_based shape (v0.1's
/// `StrategySpec` and v0.2's `Kind::SignalBased` share this exact geometry:
/// `exit`/`sizing`/`risk`).
fn recompute_signal_based(
    stop_loss_pct: f64,
    take_profit_pct: Option<f64>,
    atr: Option<&AtrExit>,
    sizing: &Sizing,
    risk: &Risk,
) -> RecomputedMetrics {
    let stop = f64_to_decimal(stop_loss_pct);
    let risk_reward = take_profit_pct.map(|tp| {
        if stop.is_zero() {
            Decimal::ZERO
        } else {
            let pct_ratio = f64_to_decimal(tp) / stop;
            match atr {
                None => pct_ratio,
                Some(a) => atr_risk_reward_floor(
                    pct_ratio,
                    a.stop_loss_mult.map(f64_to_decimal),
                    a.take_profit_mult.map(f64_to_decimal),
                ),
            }
        }
    });
    let fraction = position_fraction(sizing);
    RecomputedMetrics {
        risk_reward,
        max_loss_per_position_pct: Some(stop * fraction),
        gross_exposure_fraction: Some(fraction * Decimal::from(risk.max_positions)),
        max_gross_exposure_cap: f64_to_decimal(risk.max_gross_exposure),
        daily_loss_kill_pct: f64_to_decimal(risk.daily_loss_kill_pct),
        max_drawdown_kill_pct: f64_to_decimal(risk.max_drawdown_kill_pct),
        dca_exposure_usd: None,
    }
}

/// The lowest reward:risk an ATR spec can enter with, over every possible ATR.
///
/// Each leg is `min(mult × ATR, its percent)` (spec-engine
/// `exit::resolve_overrides`), so the ratio moves with the ATR:
///
/// - both legs ATR: `k_tp/k_sl` while neither bound binds, `tp/sl` once both
///   do, and in between only lower values → the floor is the smaller of the
///   two;
/// - stop ATR, target percent: the stop can only shrink, the ratio only grow
///   → `tp/sl`;
/// - target ATR, stop percent: a small enough ATR shrinks the target toward
///   nothing → `0`. Honest, not a bug: that geometry has no reward floor, and
///   the promotion gate should say so.
///
/// Never trust a stated number (LESSONS): the gate judges the worst case the
/// geometry allows, and the history-based target realism check (D5) judges
/// what the ATR actually was.
fn atr_risk_reward_floor(
    pct_ratio: Decimal,
    stop_mult: Option<Decimal>,
    target_mult: Option<Decimal>,
) -> Decimal {
    match (stop_mult, target_mult) {
        (None, None) | (Some(_), None) => pct_ratio,
        (None, Some(_)) => Decimal::ZERO,
        // A zero multiple cannot pass the schema or spec-engine; if one did,
        // the floor is zero rather than a division by it.
        (Some(k_sl), Some(k_tp)) => pct_ratio.min(k_tp.checked_div(k_sl).unwrap_or(Decimal::ZERO)),
    }
}

/// DCA has no per-position stop (documented exception — no R:R, no
/// `max_loss_per_position_pct`, no equity-fraction `gross_exposure_fraction`);
/// its exposure is dollar-capped instead (`dca_exposure_usd`).
fn recompute_dca(dca: &DcaSpec) -> RecomputedMetrics {
    let dca_exposure_usd = dca
        .max_invested
        .or_else(|| dca.max_buys.map(|n| dca.buy_amount * Decimal::from(n)));
    RecomputedMetrics {
        risk_reward: None,
        max_loss_per_position_pct: None,
        gross_exposure_fraction: None,
        max_gross_exposure_cap: f64_to_decimal(dca.risk.max_gross_exposure),
        daily_loss_kill_pct: f64_to_decimal(dca.risk.daily_loss_kill_pct),
        max_drawdown_kill_pct: f64_to_decimal(dca.risk.max_drawdown_kill_pct),
        dca_exposure_usd,
    }
}

/// Recompute every derived metric from `spec`'s geometry, dispatching on
/// version/kind. Never IO, never reads a stated claim — that comparison is
/// `check`'s job (Task 2).
pub fn recompute(spec: &AnySpec) -> RecomputedMetrics {
    match spec {
        AnySpec::V1(v1) => recompute_signal_based(
            v1.exit.stop_loss_pct,
            v1.exit.take_profit_pct,
            v1.exit.atr.as_ref(),
            &v1.sizing,
            &v1.risk,
        ),
        AnySpec::V2(v2) => match &v2.kind {
            Kind::SignalBased(body) => recompute_signal_based(
                body.exit.stop_loss_pct,
                body.exit.take_profit_pct,
                body.exit.atr.as_ref(),
                &body.sizing,
                &body.risk,
            ),
            Kind::Dca(dca) => recompute_dca(dca),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::spec::{
        Cadence, DataFeed, Entry, EntryRule, Evaluate, Exit, Kind, OrderType, Risk, Schedule,
        Signal, SignalBasedBody, Sizing, SpecAssetClass, SpecSide, StrategySpec, StrategySpecV2,
        Timeframe, Universe, UniverseStatic,
    };

    fn risk(max_positions: u32, max_gross_exposure: f64) -> Risk {
        Risk {
            max_positions,
            max_gross_exposure,
            daily_loss_kill_pct: 5.0,
            max_drawdown_kill_pct: 25.0,
            venue_deviation_max_bps: None,
        }
    }

    fn v1_spec(
        stop_loss_pct: f64,
        take_profit_pct: Option<f64>,
        position_pct: f64,
        max_positions: u32,
        max_gross_exposure: f64,
    ) -> StrategySpec {
        StrategySpec {
            spec_version: "0.1".to_string(),
            id: "geometry-test".to_string(),
            name: None,
            notes: None,
            universe: Universe::Static(UniverseStatic {
                asset_class: SpecAssetClass::UsEquity,
                symbols: vec!["AAPL.US".to_string()],
            }),
            data: vec![DataFeed::Bars1m],
            signals: vec![Signal::SmaCross {
                id: "x".to_string(),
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
                take_profit_pct,
                trailing_stop_pct: None,
                time_stop_bars: None,
                atr: None,
            },
            sizing: Sizing::FixedFraction { position_pct },
            risk: risk(max_positions, max_gross_exposure),
            schedule: Schedule {
                sessions: Default::default(),
                evaluate: Evaluate::OnBarClose,
                timeframe: Timeframe::D1,
            },
        }
    }

    #[test]
    fn recomputes_the_legacy_48cef61_geometry_as_137_risk_reward() {
        // The legacy bug: a model claimed R:R 2.5 while the spec's own
        // geometry (take_profit=5.48%, stop=4%) computes 1.37. This test
        // proves the GEOMETRY side of that fixture recomputes to exactly
        // 1.37 — Task 2's keystone test adds the stated=2.5 claim and
        // asserts the flag+fail.
        let spec = AnySpec::V1(v1_spec(4.0, Some(5.48), 25.0, 5, 1.0));
        let m = recompute(&spec);
        assert_eq!(m.risk_reward, Some(Decimal::new(137, 2)));
    }

    #[test]
    fn stop_only_spec_has_no_fixed_target_so_risk_reward_is_none() {
        let spec = AnySpec::V1(v1_spec(4.0, None, 25.0, 5, 1.0));
        let m = recompute(&spec);
        assert_eq!(m.risk_reward, None);
    }

    #[test]
    fn max_loss_per_position_is_stop_times_position_fraction() {
        let spec = AnySpec::V1(v1_spec(4.0, Some(5.48), 25.0, 5, 1.0));
        let m = recompute(&spec);
        // 4% stop * 25% position size = 1.00% of equity at risk per position.
        assert_eq!(m.max_loss_per_position_pct, Some(Decimal::ONE));
    }

    #[test]
    fn gross_exposure_is_position_fraction_times_max_positions() {
        let spec = AnySpec::V1(v1_spec(4.0, Some(5.48), 25.0, 5, 1.0));
        let m = recompute(&spec);
        // 25% * 5 positions = 125% of equity if every position were open at once.
        assert_eq!(m.gross_exposure_fraction, Some(Decimal::new(125, 2)));
        assert_eq!(m.max_gross_exposure_cap, Decimal::ONE);
    }

    #[test]
    fn kill_switch_bounds_are_carried_through_unchanged() {
        let spec = AnySpec::V1(v1_spec(4.0, Some(5.48), 25.0, 5, 1.0));
        let m = recompute(&spec);
        assert_eq!(m.daily_loss_kill_pct, Decimal::from(5));
        assert_eq!(m.max_drawdown_kill_pct, Decimal::from(25));
    }

    #[test]
    fn vol_target_sizing_uses_max_position_pct() {
        let mut spec = v1_spec(4.0, Some(5.48), 0.0, 5, 1.0);
        spec.sizing = Sizing::VolTarget {
            annual_vol_target_pct: 15.0,
            max_position_pct: 10.0,
        };
        let m = recompute(&AnySpec::V1(spec));
        // 4% * 10% = 0.40% of equity at risk per position.
        assert_eq!(m.max_loss_per_position_pct, Some(Decimal::new(40, 2)));
    }

    fn dca_spec(
        buy_amount: Decimal,
        max_buys: Option<u32>,
        max_invested: Option<Decimal>,
    ) -> DcaSpec {
        DcaSpec {
            universe: Universe::Static(UniverseStatic {
                asset_class: SpecAssetClass::Crypto,
                symbols: vec!["BTC-USD.X".to_string()],
            }),
            buy_amount,
            cadence: Cadence::EveryNBars { every_n_bars: 7 },
            max_buys,
            max_invested,
            take_profit_pct: None,
            risk: risk(1, 1.0),
            schedule: Schedule {
                sessions: Default::default(),
                evaluate: Evaluate::OnBarClose,
                timeframe: Timeframe::D1,
            },
        }
    }

    fn v2_dca(dca: DcaSpec) -> AnySpec {
        AnySpec::V2(StrategySpecV2 {
            spec_version: "0.2".to_string(),
            id: "dca-geometry-test".to_string(),
            name: None,
            notes: None,
            kind: Kind::Dca(dca),
        })
    }

    #[test]
    fn dca_has_no_risk_reward_and_no_per_position_stop_metrics() {
        let spec = v2_dca(dca_spec(
            Decimal::from(100),
            Some(52),
            Some(Decimal::from(5200)),
        ));
        let m = recompute(&spec);
        assert_eq!(m.risk_reward, None);
        assert_eq!(m.max_loss_per_position_pct, None);
        assert_eq!(m.gross_exposure_fraction, None);
    }

    #[test]
    fn dca_exposure_prefers_max_invested_when_set() {
        let spec = v2_dca(dca_spec(
            Decimal::from(100),
            Some(52),
            Some(Decimal::from(5200)),
        ));
        let m = recompute(&spec);
        assert_eq!(m.dca_exposure_usd, Some(Decimal::from(5200)));
    }

    #[test]
    fn dca_exposure_falls_back_to_buy_amount_times_max_buys_without_max_invested() {
        let spec = v2_dca(dca_spec(Decimal::from(100), Some(52), None));
        let m = recompute(&spec);
        assert_eq!(m.dca_exposure_usd, Some(Decimal::from(5200)));
    }

    #[test]
    fn dca_exposure_is_none_when_uncapped() {
        let spec = v2_dca(dca_spec(Decimal::from(100), None, None));
        let m = recompute(&spec);
        assert_eq!(m.dca_exposure_usd, None);
    }

    #[test]
    fn recompute_is_deterministic() {
        let spec = AnySpec::V1(v1_spec(4.0, Some(5.48), 25.0, 5, 1.0));
        assert_eq!(recompute(&spec), recompute(&spec));
    }

    /// Locks the load-bearing no-panic guard in `recompute_signal_based`: a
    /// zero `stop_loss_pct` would otherwise divide-by-zero computing
    /// `take_profit_pct / stop`. A phase-4 agent could construct exactly this
    /// spec, so this pins the CURRENT guarded behavior (risk_reward pinned to
    /// `Decimal::ZERO` when a target is stated against a zero stop) rather
    /// than merely asserting "doesn't panic".
    #[test]
    fn zero_stop_loss_does_not_panic_and_pins_risk_reward_to_zero() {
        let spec = AnySpec::V1(v1_spec(0.0, Some(5.48), 25.0, 5, 1.0));
        let m = recompute(&spec);
        assert_eq!(m.risk_reward, Some(Decimal::ZERO));
        assert_eq!(m.max_loss_per_position_pct, Some(Decimal::ZERO));
    }

    // ---- short-trading confirming tests (short-trading-design.md, slice 4) ----
    //
    // The gate recompute is PERCENTAGE-based and direction-symmetric: a short
    // loses `stop_loss_pct` if stopped and gains `take_profit_pct` if targeted,
    // IDENTICALLY to a long. So the recompute must NOT special-case side — these
    // tests pin that symmetry so a future "short formula" (which would be a bug)
    // is caught.

    /// A v0.2 `signal_based` spec with an explicit `side`, sharing the exact
    /// geometry of the v1 helper above.
    fn v2_signal_spec(
        side: SpecSide,
        stop_loss_pct: f64,
        take_profit_pct: Option<f64>,
        position_pct: f64,
        max_positions: u32,
        max_gross_exposure: f64,
    ) -> AnySpec {
        AnySpec::V2(StrategySpecV2 {
            spec_version: "0.2".to_string(),
            id: "short-geometry-test".to_string(),
            name: None,
            notes: None,
            kind: Kind::SignalBased(SignalBasedBody {
                universe: Universe::Static(UniverseStatic {
                    asset_class: SpecAssetClass::UsEquity,
                    symbols: vec!["AAPL.US".to_string()],
                }),
                data: vec![DataFeed::Bars1m],
                signals: vec![Signal::SmaCross {
                    id: "x".to_string(),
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
                    take_profit_pct,
                    trailing_stop_pct: None,
                    time_stop_bars: None,
                    atr: None,
                },
                sizing: Sizing::FixedFraction { position_pct },
                risk: risk(max_positions, max_gross_exposure),
                schedule: Schedule {
                    sessions: Default::default(),
                    evaluate: Evaluate::OnBarClose,
                    timeframe: Timeframe::D1,
                },
                side,
            }),
        })
    }

    #[test]
    fn short_and_long_specs_recompute_identically() {
        // Same percentage geometry, opposite side ⇒ identical recomputed
        // metrics. If the recompute ever grows a side-dependent branch, this
        // fails.
        let long = v2_signal_spec(SpecSide::Long, 4.0, Some(5.48), 25.0, 5, 1.0);
        let short = v2_signal_spec(SpecSide::Short, 4.0, Some(5.48), 25.0, 5, 1.0);
        assert_eq!(recompute(&long), recompute(&short));
    }

    #[test]
    fn a_short_spec_recomputes_the_same_137_risk_reward_and_1pct_max_loss() {
        let short = v2_signal_spec(SpecSide::Short, 4.0, Some(5.48), 25.0, 5, 1.0);
        let m = recompute(&short);
        assert_eq!(m.risk_reward, Some(Decimal::new(137, 2)));
        assert_eq!(m.max_loss_per_position_pct, Some(Decimal::ONE));
    }

    #[test]
    fn the_stated_neq_recomputed_gate_still_fires_for_a_short_spec() {
        use crate::check::{check, GateConfig, StatedMetric, Verdict, Violation};
        use crate::claims::StatedMetrics;

        let short = v2_signal_spec(SpecSide::Short, 4.0, Some(5.48), 25.0, 5, 1.0);
        let recomputed = recompute(&short); // risk_reward = 1.37

        // A short spec whose stated R:R (2.5) lies about its geometry (1.37) is
        // flagged AND fails — exactly as a long would be.
        let lying = StatedMetrics {
            risk_reward: Some(Decimal::new(25, 1)),
            expected_return_pct: None,
            max_loss_pct: None,
        };
        let report = check(recomputed, Some(lying), &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Fail);
        assert!(report.violations.iter().any(|v| matches!(
            v,
            Violation::StatedNeqRecomputed {
                metric: StatedMetric::RiskReward,
                recomputed: Some(r),
                enforce: true,
                ..
            } if *r == Decimal::new(137, 2)
        )));

        // An honest short claim within tolerance does NOT fire the mismatch.
        let honest = StatedMetrics {
            risk_reward: Some(Decimal::new(137, 2)),
            expected_return_pct: None,
            max_loss_pct: None,
        };
        let ok = check(recompute(&short), Some(honest), &GateConfig::default());
        assert!(ok
            .violations
            .iter()
            .all(|v| !matches!(v, Violation::StatedNeqRecomputed { .. })));
    }

    // --- ATR exits (D2) ---

    fn with_atr(stop_mult: Option<f64>, target_mult: Option<f64>) -> AnySpec {
        let mut spec = v1_spec(4.0, Some(10.0), 10.0, 1, 1.0);
        spec.exit.atr = Some(contracts::spec::AtrExit {
            period: 14,
            stop_loss_mult: stop_mult,
            take_profit_mult: target_mult,
            trailing_stop_mult: None,
        });
        AnySpec::V1(spec)
    }

    /// Both legs ATR: the floor is the smaller of the multiples' ratio (while
    /// neither bound binds) and the percents' ratio (once both do).
    #[test]
    fn atr_risk_reward_is_the_lower_of_the_two_ratios() {
        // 3/1.5 = 2 < 10/4 = 2.5
        let m = recompute(&with_atr(Some(1.5), Some(3.0)));
        assert_eq!(m.risk_reward, Some(Decimal::from(2)));
        // 6/1.5 = 4 > 2.5
        let m = recompute(&with_atr(Some(1.5), Some(6.0)));
        assert_eq!(m.risk_reward, Some(Decimal::new(25, 1)));
    }

    /// An ATR stop can only shrink: the percents' ratio is the floor.
    #[test]
    fn an_atr_stop_alone_keeps_the_percent_ratio() {
        let m = recompute(&with_atr(Some(1.5), None));
        assert_eq!(m.risk_reward, Some(Decimal::new(25, 1)));
    }

    /// An ATR target over a percent stop has no reward floor at all: a quiet
    /// enough tape shrinks the target toward nothing. The gate says so.
    #[test]
    fn an_atr_target_over_a_percent_stop_has_a_zero_floor() {
        let m = recompute(&with_atr(None, Some(3.0)));
        assert_eq!(m.risk_reward, Some(Decimal::ZERO));
    }

    /// The stop percent is still the worst case, ATR or not.
    #[test]
    fn atr_exits_leave_max_loss_at_the_stop_percent() {
        let plain = recompute(&AnySpec::V1(v1_spec(4.0, Some(10.0), 10.0, 1, 1.0)));
        let atr = recompute(&with_atr(Some(1.5), Some(3.0)));
        assert_eq!(
            atr.max_loss_per_position_pct,
            plain.max_loss_per_position_pct
        );
    }
}
