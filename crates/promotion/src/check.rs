//! Compare `geometry::recompute`'s output against an optional sidecar claim
//! and gate on configured thresholds. "Never trust model-stated numbers"
//! (LESSONS `48cef61` / DECISIONS ADR-16): the recomputed value is ALWAYS
//! what gates the verdict, even when a claim is present — `stated ≠
//! recomputed` is itself an (enforced-by-default) violation, so a stated lie
//! can never bypass the floor the way it did in the legacy system.

use rust_decimal::Decimal;
use serde::Serialize;

use crate::claims::StatedMetrics;
use crate::geometry::RecomputedMetrics;

/// Every threshold + the tolerance + enforce/shadow switches, one place.
/// Defaults are deliberately conservative; a caller (`tools/promote`, a
/// future agent-runner) can override any of them.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, serde::Deserialize)]
#[serde(default)]
pub struct GateConfig {
    pub stated_tolerance: Decimal,
    pub min_risk_reward: Decimal,
    pub max_loss_per_position_ceiling_pct: Decimal,
    pub min_sharpe: Decimal,
    pub max_drawdown_ceiling_pct: Decimal,
    pub min_trades: u32,
    pub enforce_stated_mismatch: bool,
    pub enforce_risk_reward_floor: bool,
    pub enforce_max_loss_ceiling: bool,
    pub enforce_gross_exposure_cap: bool,
    pub enforce_kill_switch_bounds: bool,
    pub enforce_min_sharpe: bool,
    pub enforce_max_drawdown_ceiling: bool,
    pub enforce_min_trades: bool,
}

impl Default for GateConfig {
    /// Mirrors the legacy shadow-then-enforce rollout: `stated ≠ recomputed`
    /// and kill-switch bounds are enforced from day one (the exact bug class
    /// that motivated this crate); the numeric threshold gates start
    /// enforced too but with a conservative floor/ceiling a caller can
    /// shadow-mode by flipping the matching `enforce_*` flag to `false`
    /// without touching the threshold itself.
    fn default() -> Self {
        Self {
            stated_tolerance: Decimal::new(1, 2), // 0.01
            min_risk_reward: Decimal::new(15, 1), // 1.5
            max_loss_per_position_ceiling_pct: Decimal::from(5),
            min_sharpe: Decimal::ZERO,
            max_drawdown_ceiling_pct: Decimal::from(25),
            min_trades: 1,
            enforce_stated_mismatch: true,
            enforce_risk_reward_floor: true,
            enforce_max_loss_ceiling: true,
            enforce_gross_exposure_cap: true,
            enforce_kill_switch_bounds: true,
            enforce_min_sharpe: true,
            enforce_max_drawdown_ceiling: true,
            enforce_min_trades: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Verdict {
    Pass,
    Fail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum StatedMetric {
    RiskReward,
    MaxLossPct,
    ExpectedReturnPct,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum KillSwitchField {
    DailyLossKillPct,
    MaxDrawdownKillPct,
}

/// One gate failure or flag. Every variant carries `enforce` — `true` means
/// this violation fails the verdict; `false` records it for visibility only
/// (the legacy system's shadow-mode pattern, generalized to every gate here).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub enum Violation {
    /// A stated claim disagrees with the geometry-recomputed value — flagged
    /// EVEN THOUGH a value was recomputed (the structural fix for the legacy
    /// bug, which only recomputed when the model omitted a number).
    /// `recomputed = None` covers "stated a number against a spec with no
    /// fixed target" (e.g. R:R claimed on a stop-only spec).
    StatedNeqRecomputed {
        metric: StatedMetric,
        stated: Decimal,
        recomputed: Option<Decimal>,
        enforce: bool,
    },
    RiskRewardBelowMin {
        recomputed: Decimal,
        min: Decimal,
        enforce: bool,
    },
    MaxLossAboveCeiling {
        recomputed: Decimal,
        ceiling: Decimal,
        enforce: bool,
    },
    GrossExposureExceedsCap {
        recomputed: Decimal,
        cap: Decimal,
        enforce: bool,
    },
    KillSwitchOutOfBounds {
        field: KillSwitchField,
        value: Decimal,
        enforce: bool,
    },
    SharpeBelowMin {
        recomputed: Decimal,
        min: Decimal,
        enforce: bool,
    },
    MaxDrawdownAboveCeiling {
        recomputed: Decimal,
        ceiling: Decimal,
        enforce: bool,
    },
    TooFewTrades {
        recomputed: u32,
        min: u32,
        enforce: bool,
    },
}

impl Violation {
    pub fn is_enforced(&self) -> bool {
        match self {
            Violation::StatedNeqRecomputed { enforce, .. }
            | Violation::RiskRewardBelowMin { enforce, .. }
            | Violation::MaxLossAboveCeiling { enforce, .. }
            | Violation::GrossExposureExceedsCap { enforce, .. }
            | Violation::KillSwitchOutOfBounds { enforce, .. }
            | Violation::SharpeBelowMin { enforce, .. }
            | Violation::MaxDrawdownAboveCeiling { enforce, .. }
            | Violation::TooFewTrades { enforce, .. } => *enforce,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GateReport {
    pub recomputed: RecomputedMetrics,
    pub stated: Option<StatedMetrics>,
    pub violations: Vec<Violation>,
    pub verdict: Verdict,
}

fn verdict_of(violations: &[Violation]) -> Verdict {
    if violations.iter().any(Violation::is_enforced) {
        Verdict::Fail
    } else {
        Verdict::Pass
    }
}

/// `|stated - recomputed| > tolerance`, OR a stated value against a `None`
/// recompute (no fixed target/no per-position stop to compare against) — both
/// are `stated ≠ recomputed`.
fn mismatches(stated: Decimal, recomputed: Option<Decimal>, tolerance: Decimal) -> bool {
    match recomputed {
        Some(r) => (stated - r).abs() > tolerance,
        None => true,
    }
}

fn check_stated(
    stated: &StatedMetrics,
    recomputed: &RecomputedMetrics,
    config: &GateConfig,
    out: &mut Vec<Violation>,
) {
    if let Some(claimed_rr) = stated.risk_reward {
        if mismatches(claimed_rr, recomputed.risk_reward, config.stated_tolerance) {
            out.push(Violation::StatedNeqRecomputed {
                metric: StatedMetric::RiskReward,
                stated: claimed_rr,
                recomputed: recomputed.risk_reward,
                enforce: config.enforce_stated_mismatch,
            });
        }
    }
    if let Some(claimed_loss) = stated.max_loss_pct {
        if mismatches(
            claimed_loss,
            recomputed.max_loss_per_position_pct,
            config.stated_tolerance,
        ) {
            out.push(Violation::StatedNeqRecomputed {
                metric: StatedMetric::MaxLossPct,
                stated: claimed_loss,
                recomputed: recomputed.max_loss_per_position_pct,
                enforce: config.enforce_stated_mismatch,
            });
        }
    }
    // `expected_return_pct` has no geometry-level counterpart. It is compared
    // against the backtest's total return in `fold_backtest_gates`, which every
    // promoter (core-api, agent-runner, tools/promote) calls.
}

/// A stated `expected_return_pct` against the return the backtest measured
/// (#103). For a long time this comment and the architect prompt both said
/// `tools/promote` made this comparison, and nothing did, so a claimed +40% on
/// a spec that backtested at -20% was stored unflagged in `report.stated`.
fn check_stated_return(
    stated: &StatedMetrics,
    bt: &BacktestThresholds,
    config: &GateConfig,
    out: &mut Vec<Violation>,
) {
    if let Some(claimed) = stated.expected_return_pct {
        if mismatches(claimed, Some(bt.total_return_pct), config.stated_tolerance) {
            out.push(Violation::StatedNeqRecomputed {
                metric: StatedMetric::ExpectedReturnPct,
                stated: claimed,
                recomputed: Some(bt.total_return_pct),
                enforce: config.enforce_stated_mismatch,
            });
        }
    }
}

fn check_risk_reward_floor(m: &RecomputedMetrics, config: &GateConfig, out: &mut Vec<Violation>) {
    if let Some(rr) = m.risk_reward {
        if rr < config.min_risk_reward {
            out.push(Violation::RiskRewardBelowMin {
                recomputed: rr,
                min: config.min_risk_reward,
                enforce: config.enforce_risk_reward_floor,
            });
        }
    }
}

fn check_max_loss_ceiling(m: &RecomputedMetrics, config: &GateConfig, out: &mut Vec<Violation>) {
    if let Some(loss) = m.max_loss_per_position_pct {
        if loss > config.max_loss_per_position_ceiling_pct {
            out.push(Violation::MaxLossAboveCeiling {
                recomputed: loss,
                ceiling: config.max_loss_per_position_ceiling_pct,
                enforce: config.enforce_max_loss_ceiling,
            });
        }
    }
}

/// Compares the recomputed exposure against the SPEC'S OWN declared cap
/// (`RecomputedMetrics.max_gross_exposure_cap`, from `Risk.max_gross_exposure`)
/// — a self-consistency check on the spec's geometry, not an external
/// threshold (design: "position_fraction × Risk.max_positions vs
/// Risk.max_gross_exposure").
fn check_gross_exposure_cap(m: &RecomputedMetrics, config: &GateConfig, out: &mut Vec<Violation>) {
    if let Some(exposure) = m.gross_exposure_fraction {
        if exposure > m.max_gross_exposure_cap {
            out.push(Violation::GrossExposureExceedsCap {
                recomputed: exposure,
                cap: m.max_gross_exposure_cap,
                enforce: config.enforce_gross_exposure_cap,
            });
        }
    }
}

fn check_kill_switch_bounds(m: &RecomputedMetrics, config: &GateConfig, out: &mut Vec<Violation>) {
    let zero = Decimal::ZERO;
    let hundred = Decimal::from(100);
    if m.daily_loss_kill_pct <= zero || m.daily_loss_kill_pct >= hundred {
        out.push(Violation::KillSwitchOutOfBounds {
            field: KillSwitchField::DailyLossKillPct,
            value: m.daily_loss_kill_pct,
            enforce: config.enforce_kill_switch_bounds,
        });
    }
    if m.max_drawdown_kill_pct <= zero || m.max_drawdown_kill_pct >= hundred {
        out.push(Violation::KillSwitchOutOfBounds {
            field: KillSwitchField::MaxDrawdownKillPct,
            value: m.max_drawdown_kill_pct,
            enforce: config.enforce_kill_switch_bounds,
        });
    }
}

/// The subset of a backtest's output needed for threshold gating — kept
/// separate from any specific backtest report type (e.g. `backtester::Metrics`)
/// so this crate has no dependency on the backtester tool; `tools/promote`
/// maps `backtester::Metrics` into this at the call site.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BacktestThresholds {
    pub sharpe: Decimal,
    pub max_drawdown_pct: Decimal,
    pub num_trades: u32,
    /// The run's total return, in percent. What a stated
    /// `expected_return_pct` is compared against (#103).
    pub total_return_pct: Decimal,
}

fn check_backtest_gates(bt: &BacktestThresholds, config: &GateConfig, out: &mut Vec<Violation>) {
    if bt.sharpe < config.min_sharpe {
        out.push(Violation::SharpeBelowMin {
            recomputed: bt.sharpe,
            min: config.min_sharpe,
            enforce: config.enforce_min_sharpe,
        });
    }
    if bt.max_drawdown_pct > config.max_drawdown_ceiling_pct {
        out.push(Violation::MaxDrawdownAboveCeiling {
            recomputed: bt.max_drawdown_pct,
            ceiling: config.max_drawdown_ceiling_pct,
            enforce: config.enforce_max_drawdown_ceiling,
        });
    }
    if bt.num_trades < config.min_trades {
        out.push(Violation::TooFewTrades {
            recomputed: bt.num_trades,
            min: config.min_trades,
            enforce: config.enforce_min_trades,
        });
    }
}

/// Fold backtest-metric threshold gates into an existing `GateReport` (from
/// `check`), appending violations and recomputing the verdict. Kept separate
/// from `check` (Task 2) so the geometry-only gate stays callable on its own
/// (e.g. a quick pre-backtest sanity check) — `tools/promote` (Task 5) calls
/// both in sequence.
pub fn fold_backtest_gates(
    mut report: GateReport,
    bt: &BacktestThresholds,
    config: &GateConfig,
) -> GateReport {
    check_backtest_gates(bt, config, &mut report.violations);
    if let Some(stated) = &report.stated {
        check_stated_return(stated, bt, config, &mut report.violations);
    }
    report.verdict = verdict_of(&report.violations);
    report
}

/// Run every gate over an already-recomputed spec + an optional stated
/// claim, returning the full report. The verdict is `Fail` iff any violation
/// is enforced — a shadow-mode-only violation (`enforce: false`) is still
/// recorded but never fails the gate.
pub fn check(
    recomputed: RecomputedMetrics,
    stated: Option<StatedMetrics>,
    config: &GateConfig,
) -> GateReport {
    let mut violations = Vec::new();
    if let Some(s) = &stated {
        check_stated(s, &recomputed, config, &mut violations);
    }
    check_risk_reward_floor(&recomputed, config, &mut violations);
    check_max_loss_ceiling(&recomputed, config, &mut violations);
    check_gross_exposure_cap(&recomputed, config, &mut violations);
    check_kill_switch_bounds(&recomputed, config, &mut violations);
    let verdict = verdict_of(&violations);
    GateReport {
        recomputed,
        stated,
        violations,
        verdict,
    }
}

/// Build a [`GateConfig`] from the environment.
///
/// Lives HERE, not in core-api, because two services fold these gates: core-api
/// decides the authoritative verdict, and agent-runner runs an advisory
/// pre-gate before submitting. While each read its own keys they disagreed —
/// the factory judged at `min_trades: 1` and zero fees while the registry
/// required 10 trades at 25bps, so the factory logged `verdict: Pass` for specs
/// that were then rejected (2026-08-14). One implementation, one set of keys,
/// no drift.
///
/// Defaults are [`GateConfig::default()`], so an unconfigured deployment
/// behaves exactly as it did before this was configurable.
pub fn gate_config_from_env() -> GateConfig {
    let d = GateConfig::default();
    GateConfig {
        stated_tolerance: common::config::env_parse(
            "PROMOTION_STATED_TOLERANCE",
            d.stated_tolerance,
        ),
        min_risk_reward: common::config::env_parse("PROMOTION_MIN_RISK_REWARD", d.min_risk_reward),
        max_loss_per_position_ceiling_pct: common::config::env_parse(
            "PROMOTION_MAX_LOSS_CEILING_PCT",
            d.max_loss_per_position_ceiling_pct,
        ),
        min_sharpe: common::config::env_parse("PROMOTION_MIN_SHARPE", d.min_sharpe),
        max_drawdown_ceiling_pct: common::config::env_parse(
            "PROMOTION_MAX_DRAWDOWN_CEILING_PCT",
            d.max_drawdown_ceiling_pct,
        ),
        min_trades: common::config::env_parse("PROMOTION_MIN_TRADES", d.min_trades),
        enforce_stated_mismatch: common::config::env_parse(
            "PROMOTION_ENFORCE_STATED_MISMATCH",
            d.enforce_stated_mismatch,
        ),
        enforce_risk_reward_floor: common::config::env_parse(
            "PROMOTION_ENFORCE_RISK_REWARD_FLOOR",
            d.enforce_risk_reward_floor,
        ),
        enforce_max_loss_ceiling: common::config::env_parse(
            "PROMOTION_ENFORCE_MAX_LOSS_CEILING",
            d.enforce_max_loss_ceiling,
        ),
        enforce_gross_exposure_cap: common::config::env_parse(
            "PROMOTION_ENFORCE_GROSS_EXPOSURE_CAP",
            d.enforce_gross_exposure_cap,
        ),
        enforce_kill_switch_bounds: common::config::env_parse(
            "PROMOTION_ENFORCE_KILL_SWITCH_BOUNDS",
            d.enforce_kill_switch_bounds,
        ),
        enforce_min_sharpe: common::config::env_parse(
            "PROMOTION_ENFORCE_MIN_SHARPE",
            d.enforce_min_sharpe,
        ),
        enforce_max_drawdown_ceiling: common::config::env_parse(
            "PROMOTION_ENFORCE_MAX_DRAWDOWN_CEILING",
            d.enforce_max_drawdown_ceiling,
        ),
        enforce_min_trades: common::config::env_parse(
            "PROMOTION_ENFORCE_MIN_TRADES",
            d.enforce_min_trades,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_metrics() -> RecomputedMetrics {
        RecomputedMetrics {
            risk_reward: Some(Decimal::new(137, 2)), // 1.37, the legacy fixture
            max_loss_per_position_pct: Some(Decimal::ONE),
            gross_exposure_fraction: Some(Decimal::new(125, 2)),
            max_gross_exposure_cap: Decimal::new(15, 1),
            daily_loss_kill_pct: Decimal::from(5),
            max_drawdown_kill_pct: Decimal::from(25),
            dca_exposure_usd: None,
        }
    }

    #[test]
    fn the_legacy_48cef61_stated_lie_is_flagged_and_fails_the_verdict() {
        // The exact legacy bug: geometry recomputes R:R=1.37, the model
        // (falsely) claims 2.5. The old gate only recomputed when the model
        // OMITTED a number, so a stated lie sailed through; this gate
        // ALWAYS recomputes and compares, so the lie is caught even though a
        // recomputed value existed all along.
        let stated = StatedMetrics {
            risk_reward: Some(Decimal::new(25, 1)), // 2.5
            expected_return_pct: None,
            max_loss_pct: None,
        };
        let report = check(base_metrics(), Some(stated), &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Fail);
        assert!(report.violations.iter().any(|v| matches!(
            v,
            Violation::StatedNeqRecomputed {
                metric: StatedMetric::RiskReward,
                stated,
                recomputed: Some(r),
                enforce: true,
            } if *stated == Decimal::new(25, 1) && *r == Decimal::new(137, 2)
        )));
    }

    #[test]
    fn a_stated_risk_reward_against_a_none_recompute_is_flagged() {
        let mut metrics = base_metrics();
        metrics.risk_reward = None; // stop-only spec
        let stated = StatedMetrics {
            risk_reward: Some(Decimal::new(25, 1)),
            expected_return_pct: None,
            max_loss_pct: None,
        };
        let report = check(metrics, Some(stated), &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Fail);
        assert!(report.violations.iter().any(|v| matches!(
            v,
            Violation::StatedNeqRecomputed {
                recomputed: None,
                ..
            }
        )));
    }

    #[test]
    fn a_stated_claim_within_tolerance_is_not_flagged() {
        let stated = StatedMetrics {
            risk_reward: Some(Decimal::new(1371, 3)), // 1.371, within 0.01 of 1.37
            expected_return_pct: None,
            max_loss_pct: None,
        };
        let report = check(base_metrics(), Some(stated), &GateConfig::default());
        assert!(report
            .violations
            .iter()
            .all(|v| !matches!(v, Violation::StatedNeqRecomputed { .. })));
    }

    #[test]
    fn no_stated_claim_means_no_stated_mismatch_violations() {
        let report = check(base_metrics(), None, &GateConfig::default());
        assert!(report
            .violations
            .iter()
            .all(|v| !matches!(v, Violation::StatedNeqRecomputed { .. })));
    }

    #[test]
    fn risk_reward_below_the_configured_floor_fails() {
        let mut metrics = base_metrics();
        metrics.risk_reward = Some(Decimal::ONE); // 1.0 < default min 1.5
        let report = check(metrics, None, &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Fail);
        assert!(report
            .violations
            .iter()
            .any(|v| matches!(v, Violation::RiskRewardBelowMin { enforce: true, .. })));
    }

    #[test]
    fn a_shadow_mode_violation_is_recorded_but_does_not_fail_the_verdict() {
        let mut metrics = base_metrics();
        metrics.risk_reward = Some(Decimal::ONE);
        let config = GateConfig {
            enforce_risk_reward_floor: false,
            ..GateConfig::default()
        };
        let report = check(metrics, None, &config);
        assert_eq!(report.verdict, Verdict::Pass);
        assert!(report
            .violations
            .iter()
            .any(|v| matches!(v, Violation::RiskRewardBelowMin { enforce: false, .. })));
    }

    #[test]
    fn max_loss_above_the_ceiling_fails() {
        let mut metrics = base_metrics();
        metrics.max_loss_per_position_pct = Some(Decimal::from(10)); // > 5% default ceiling
        let report = check(metrics, None, &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Fail);
    }

    #[test]
    fn gross_exposure_above_the_spec_declared_cap_fails() {
        let mut metrics = base_metrics();
        metrics.gross_exposure_fraction = Some(Decimal::from(2)); // > 1.5 declared cap
        let report = check(metrics, None, &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Fail);
    }

    #[test]
    fn kill_switch_bounds_out_of_range_fails() {
        let mut metrics = base_metrics();
        metrics.daily_loss_kill_pct = Decimal::ZERO; // not in (0, 100)
        let report = check(metrics, None, &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Fail);
        assert!(report.violations.iter().any(|v| matches!(
            v,
            Violation::KillSwitchOutOfBounds {
                field: KillSwitchField::DailyLossKillPct,
                ..
            }
        )));
    }

    #[test]
    fn a_clean_spec_with_no_claim_passes() {
        // `base_metrics()`'s risk_reward (1.37, the legacy fixture used to
        // drive the stated-mismatch tests) sits below the default 1.5 floor
        // by design, so a "clean" spec needs its own risk_reward that clears
        // every gate — otherwise this would spuriously trip
        // `RiskRewardBelowMin` and isn't actually testing "no violations".
        let mut metrics = base_metrics();
        metrics.risk_reward = Some(Decimal::from(2));
        let report = check(metrics, None, &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Pass);
        assert!(report.violations.is_empty());
    }

    #[test]
    fn dca_geometry_with_no_claim_passes_without_gating_on_none_fields() {
        let dca_metrics = RecomputedMetrics {
            risk_reward: None,
            max_loss_per_position_pct: None,
            gross_exposure_fraction: None,
            max_gross_exposure_cap: Decimal::ONE,
            daily_loss_kill_pct: Decimal::from(5),
            max_drawdown_kill_pct: Decimal::from(25),
            dca_exposure_usd: Some(Decimal::from(5200)),
        };
        let report = check(dca_metrics, None, &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Pass);
        assert!(report.violations.is_empty());
    }

    #[test]
    fn check_is_deterministic() {
        let stated = StatedMetrics {
            risk_reward: Some(Decimal::new(25, 1)),
            expected_return_pct: None,
            max_loss_pct: None,
        };
        let a = check(base_metrics(), Some(stated), &GateConfig::default());
        let b = check(base_metrics(), Some(stated), &GateConfig::default());
        assert_eq!(a, b);
    }

    #[test]
    fn sharpe_below_the_floor_fails() {
        let report = check(base_metrics(), None, &GateConfig::default());
        let bt = BacktestThresholds {
            sharpe: Decimal::new(-5, 1), // -0.5 < default min 0
            max_drawdown_pct: Decimal::from(10),
            num_trades: 5,
            total_return_pct: Decimal::ZERO,
        };
        let report = fold_backtest_gates(report, &bt, &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Fail);
        assert!(report
            .violations
            .iter()
            .any(|v| matches!(v, Violation::SharpeBelowMin { enforce: true, .. })));
    }

    #[test]
    fn max_drawdown_above_the_ceiling_fails() {
        let report = check(base_metrics(), None, &GateConfig::default());
        let bt = BacktestThresholds {
            sharpe: Decimal::ONE,
            max_drawdown_pct: Decimal::from(30), // > default ceiling 25
            num_trades: 5,
            total_return_pct: Decimal::ZERO,
        };
        let report = fold_backtest_gates(report, &bt, &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Fail);
        assert!(report
            .violations
            .iter()
            .any(|v| matches!(v, Violation::MaxDrawdownAboveCeiling { enforce: true, .. })));
    }

    #[test]
    fn too_few_trades_fails() {
        let report = check(base_metrics(), None, &GateConfig::default());
        let bt = BacktestThresholds {
            sharpe: Decimal::ONE,
            max_drawdown_pct: Decimal::from(10),
            num_trades: 0, // < default min 1
            total_return_pct: Decimal::ZERO,
        };
        let report = fold_backtest_gates(report, &bt, &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Fail);
        assert!(report
            .violations
            .iter()
            .any(|v| matches!(v, Violation::TooFewTrades { enforce: true, .. })));
    }

    #[test]
    fn backtest_gates_pass_with_healthy_metrics() {
        let mut metrics = base_metrics();
        metrics.risk_reward = Some(Decimal::from(2)); // clean: passes 1.5 floor
        let report = check(metrics, None, &GateConfig::default());
        let bt = BacktestThresholds {
            sharpe: Decimal::ONE,
            max_drawdown_pct: Decimal::from(10),
            num_trades: 5,
            total_return_pct: Decimal::ZERO,
        };
        let report = fold_backtest_gates(report, &bt, &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Pass);
        assert!(report.violations.is_empty());
    }

    #[test]
    fn fold_backtest_gates_preserves_prior_geometry_violations() {
        // A geometry violation already in the report survives folding — the
        // combined report still fails even when the backtest itself is healthy.
        let mut metrics = base_metrics();
        metrics.risk_reward = Some(Decimal::from(2)); // clean on other gates
        metrics.daily_loss_kill_pct = Decimal::ZERO; // explicit violation
        let report = check(metrics, None, &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Fail); // pre-fold: already failing
        let bt = BacktestThresholds {
            sharpe: Decimal::ONE,
            max_drawdown_pct: Decimal::from(10),
            num_trades: 5,
            total_return_pct: Decimal::ZERO,
        };
        let report = fold_backtest_gates(report, &bt, &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Fail);
        assert_eq!(report.violations.len(), 1); // unchanged, no new backtest violations
    }

    fn backtest_returning(total_return_pct: Decimal) -> BacktestThresholds {
        BacktestThresholds {
            sharpe: Decimal::ONE,
            max_drawdown_pct: Decimal::from(10),
            num_trades: 5,
            total_return_pct,
        }
    }

    fn clean_report_stating_return(expected_return_pct: Option<Decimal>) -> GateReport {
        let mut metrics = base_metrics();
        metrics.risk_reward = Some(Decimal::from(2)); // clean on every other gate
        let stated = StatedMetrics {
            risk_reward: None,
            expected_return_pct,
            max_loss_pct: None,
        };
        check(metrics, Some(stated), &GateConfig::default())
    }

    /// #103, the issue's own scenario: the architect states +40% for a spec
    /// that backtests at -20%. The claim has no geometry counterpart, so the
    /// backtest fold is the one place it can be compared, and it must be
    /// flagged the way every other stated number is.
    #[test]
    fn a_stated_expected_return_the_backtest_contradicts_is_flagged_and_fails() {
        let report = clean_report_stating_return(Some(Decimal::from(40)));
        assert_eq!(report.verdict, Verdict::Pass, "geometry alone is clean");

        let report = fold_backtest_gates(
            report,
            &backtest_returning(Decimal::from(-20)),
            &GateConfig::default(),
        );

        assert_eq!(report.verdict, Verdict::Fail);
        assert!(report.violations.iter().any(|v| matches!(
            v,
            Violation::StatedNeqRecomputed {
                metric: StatedMetric::ExpectedReturnPct,
                stated,
                recomputed: Some(r),
                enforce: true,
            } if *stated == Decimal::from(40) && *r == Decimal::from(-20)
        )));
    }

    #[test]
    fn a_stated_expected_return_within_tolerance_is_not_flagged() {
        let report = clean_report_stating_return(Some(Decimal::new(283, 2))); // 2.83
        let report = fold_backtest_gates(
            report,
            &backtest_returning(Decimal::new(2835, 3)), // 2.835, within 0.01
            &GateConfig::default(),
        );
        assert_eq!(report.verdict, Verdict::Pass);
        assert!(report.violations.is_empty());
    }

    #[test]
    fn an_omitted_expected_return_is_never_a_violation() {
        let report = fold_backtest_gates(
            clean_report_stating_return(None),
            &backtest_returning(Decimal::from(-20)),
            &GateConfig::default(),
        );
        assert_eq!(report.verdict, Verdict::Pass);
        assert!(report.violations.is_empty());
    }

    /// The existing shadow switch covers it like every other stated metric.
    #[test]
    fn the_stated_mismatch_switch_shadows_an_expected_return_mismatch() {
        let config = GateConfig {
            enforce_stated_mismatch: false,
            ..GateConfig::default()
        };
        let report = fold_backtest_gates(
            clean_report_stating_return(Some(Decimal::from(40))),
            &backtest_returning(Decimal::from(-20)),
            &config,
        );
        assert_eq!(report.verdict, Verdict::Pass);
        assert_eq!(report.violations.len(), 1, "still recorded");
    }

    #[test]
    fn gate_config_deserializes_with_partial_overrides() {
        let config: GateConfig = serde_json::from_str(r#"{"min_risk_reward": "2.0"}"#).unwrap();
        assert_eq!(config.min_risk_reward, Decimal::from(2));
        // every other field falls back to the default
        assert_eq!(config.min_trades, GateConfig::default().min_trades);
        assert_eq!(
            config.enforce_stated_mismatch,
            GateConfig::default().enforce_stated_mismatch
        );
    }
}
