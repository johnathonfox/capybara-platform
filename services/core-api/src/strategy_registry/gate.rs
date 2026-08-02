//! **R-BL4 — core-api decides the verdict; the submitter only proposes one.**
//!
//! `POST /strategies/{id}/versions/{version}/promotion` used to parse a single
//! `verdict` string out of the submitted body and store everything else as
//! opaque jsonb. Nothing checked that a gauntlet ever ran, that the
//! `recomputed` block was real, or that `stated == recomputed`. R-BL1's write
//! gate narrowed *who* may post; it did nothing about *what* they may claim —
//! and `agent-runner`, the LLM service, holds the same `BOT_SERVICE_TOKEN` as
//! `tools/promote`, so "an LLM asserted Pass" and "the gauntlet returned Pass"
//! were indistinguishable on the wire.
//!
//! # Why core-api can check this at all
//!
//! `promotion::geometry::recompute` takes **only the spec** — no bars, no
//! backtest, no external state — and core-api already holds the spec for every
//! `(id, version)` in `strategies.spec`. So the geometry half of the gauntlet
//! is independently reproducible server-side from data the submitter does not
//! control. That is the whole leverage here.
//!
//! # The asymmetry, which is the point
//!
//! **A submitted `Fail` is trusted. A submitted `Pass` is not.**
//!
//! core-api cannot reproduce the *backtest* half (Sharpe, drawdown, trade
//! count) — that needs bars and a backtester run. So a `Fail` may rest on
//! evidence core-api cannot see, and refusing it would be wrong. A `Pass`, by
//! contrast, is a claim that **every** gate passed, including the ones
//! core-api can check itself. Any enforced geometry violation therefore
//! contradicts it outright.
//!
//! This fails closed in the direction that matters: the worst outcome of a bug
//! here is a legitimate strategy being refused promotion, never a forged one
//! being approved.
//!
//! # This module is only half the gate
//!
//! It covers **geometry**. The backtest half — Sharpe, drawdown, trade count —
//! is [`super::backtest_gate`], which does not verify the submitted numbers at
//! all: core-api runs its own backtest over its own bars and gates on that.
//! A `Pass` needs **both** halves, and the handler requires them in that
//! order.
//!
//! Read `backtest_gate`'s module doc before changing either; the asymmetry
//! above (trust a `Fail`, never a `Pass`) is what makes composing them safe.

use promotion::check::{self, GateConfig, Verdict};
use promotion::claims::StatedMetrics;
use promotion::geometry::{self, RecomputedMetrics};

/// Why a submitted promotion report was refused.
#[derive(Debug, Clone, PartialEq)]
pub enum GateRefusal {
    /// The body carried no recognizable `verdict`.
    NoVerdict,
    /// The stored spec could not be parsed. **Not the submitter's fault** —
    /// `POST /strategies` validated it through `parse_any` before storing, so
    /// reaching this means the stored row is corrupt. Distinguished from the
    /// submitter-fault variants so the handler can answer 500 rather than
    /// blaming the caller for a server-side problem.
    StoredSpecUnparseable(String),
    /// The submitted report has no `recomputed` block, or one that does not
    /// decode. A report without it is not a gauntlet output.
    RecomputedMissing,
    /// The submitted `recomputed` block disagrees with core-api's own
    /// recompute of the stored spec. **This is the fabrication check, and it
    /// is config-free** — no thresholds, no tolerances, just "are these the
    /// numbers this spec actually produces". It cannot false-positive on a
    /// threshold disagreement between core-api and the submitter.
    RecomputedMismatch {
        ours: Box<RecomputedMetrics>,
        theirs: Box<RecomputedMetrics>,
    },
    /// The submitter claimed `Pass` while core-api's own gates, run over its
    /// own recompute, produce enforced violations.
    PassContradicted { violations: Vec<String> },
}

impl GateRefusal {
    /// A short, stable code for the response body. Never interpolates a
    /// submitter-supplied string.
    pub fn code(&self) -> &'static str {
        match self {
            GateRefusal::NoVerdict => "no_verdict",
            GateRefusal::StoredSpecUnparseable(_) => "stored_spec_unparseable",
            GateRefusal::RecomputedMissing => "recomputed_missing",
            GateRefusal::RecomputedMismatch { .. } => "recomputed_mismatch",
            GateRefusal::PassContradicted { .. } => "pass_contradicted",
        }
    }
}

/// core-api's own gate thresholds, from env.
///
/// CLAUDE.md: *config via env + overlay values, no config constants in code.*
/// The first cut of this module hardcoded `GateConfig::default()` at both call
/// sites, which made the promotion policy unchangeable without a rebuild —
/// and left no way to shadow-mode a gate, which is exactly what
/// `GateConfig`'s own doc describes the `enforce_*` flags for.
///
/// Defaults are `GateConfig::default()`, so an unconfigured deployment behaves
/// exactly as before this was added.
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

/// Read the submitted `verdict` string. Mirrors `db::Verdict::from_report_json`
/// but yields `promotion`'s `Verdict`, which is what `check` speaks.
fn submitted_verdict(report: &serde_json::Value) -> Option<Verdict> {
    match report.get("verdict").and_then(|v| v.as_str()) {
        Some("Pass") => Some(Verdict::Pass),
        Some("Fail") => Some(Verdict::Fail),
        _ => None,
    }
}

/// Decide the verdict that will actually be recorded.
///
/// `stored_spec` is the spec jsonb from `strategies` at this `(id, version)` —
/// **not** anything the submitter sent. That is what makes this a check rather
/// than a restatement of the submitter's own claim.
pub fn authoritative_verdict(
    stored_spec: &serde_json::Value,
    report: &serde_json::Value,
    config: &GateConfig,
) -> Result<Verdict, GateRefusal> {
    let Some(claimed) = submitted_verdict(report) else {
        return Err(GateRefusal::NoVerdict);
    };

    let spec = contracts::spec::parse_any(&stored_spec.to_string())
        .map_err(|e| GateRefusal::StoredSpecUnparseable(e.to_string()))?;
    let ours = geometry::recompute(&spec);

    // Gate A -- the fabrication check. Config-free: purely "does the report
    // describe the spec we are holding". A submitter who invented the numbers
    // fails here regardless of what thresholds anyone is running.
    let Some(theirs) = report.get("recomputed") else {
        return Err(GateRefusal::RecomputedMissing);
    };
    let theirs: RecomputedMetrics =
        serde_json::from_value(theirs.clone()).map_err(|_| GateRefusal::RecomputedMissing)?;
    if theirs != ours {
        return Err(GateRefusal::RecomputedMismatch {
            ours: Box::new(ours),
            theirs: Box::new(theirs),
        });
    }

    // Gate B -- run our own gates over our own recompute. `stated` is read
    // from the report because it is a *claim the author made*, and the whole
    // point of `check_stated` is to catch it disagreeing with the recompute.
    // Absent or malformed `stated` is `None`, which is legitimate (the sidecar
    // is optional) and simply skips that gate.
    let stated: Option<StatedMetrics> = report
        .get("stated")
        .and_then(|s| serde_json::from_value(s.clone()).ok());
    let our_report = check::check(ours, stated, config);

    match (claimed, our_report.verdict) {
        // They claim Pass and our gates agree: accept. The backtest half is
        // still theirs to assert -- see the module doc.
        (Verdict::Pass, Verdict::Pass) => Ok(Verdict::Pass),
        // They claim Pass, our gates say Fail: refuse loudly. Nothing is
        // recorded, so a forged approval never reaches the registry.
        (Verdict::Pass, Verdict::Fail) => Err(GateRefusal::PassContradicted {
            violations: our_report
                .violations
                .iter()
                .filter(|v| v.is_enforced())
                .map(|v| format!("{v:?}"))
                .collect(),
        }),
        // They claim Fail. Trusted either way: it may rest on backtest
        // evidence core-api cannot reproduce, and a Fail cannot approve
        // anything, so trusting it is safe in the direction that matters.
        (Verdict::Fail, _) => Ok(Verdict::Fail),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;
    use serde_json::json;

    /// The registry's own example spec, which is what a real caller registers.
    fn stored_spec() -> serde_json::Value {
        serde_json::from_str(include_str!(
            "../../../../contracts/schemas/examples/btc-reversion-v1.json"
        ))
        .unwrap()
    }

    /// An honest report: the recomputed block is exactly what the spec yields.
    fn honest_report(verdict: &str) -> serde_json::Value {
        let spec = contracts::spec::parse_any(&stored_spec().to_string()).unwrap();
        let ours = geometry::recompute(&spec);
        json!({
            "verdict": verdict,
            "recomputed": serde_json::to_value(ours).unwrap(),
        })
    }

    #[test]
    fn an_honest_pass_is_accepted() {
        let v = authoritative_verdict(
            &stored_spec(),
            &honest_report("Pass"),
            &GateConfig::default(),
        );
        assert_eq!(
            v,
            Ok(Verdict::Pass),
            "the example spec should pass its own gates"
        );
    }

    /// **R-BL4 itself.** A hand-written `{"verdict":"Pass"}` — the exact body
    /// the backlog entry describes — carries no `recomputed` block, so it is
    /// not a gauntlet output and never reaches the registry.
    #[test]
    fn a_bare_forged_pass_is_refused() {
        let err = authoritative_verdict(
            &stored_spec(),
            &json!({ "verdict": "Pass" }),
            &GateConfig::default(),
        )
        .unwrap_err();
        assert_eq!(err.code(), "recomputed_missing");
    }

    /// The subtler forgery: a well-formed report whose numbers were invented.
    /// Caught by comparing against core-api's own recompute of the stored
    /// spec, with no threshold involved.
    #[test]
    fn a_fabricated_recomputed_block_is_refused() {
        let mut report = honest_report("Pass");
        report["recomputed"]["risk_reward"] = json!("99.0");
        let err =
            authoritative_verdict(&stored_spec(), &report, &GateConfig::default()).unwrap_err();
        assert_eq!(err.code(), "recomputed_mismatch");
    }

    /// A `Pass` claimed over geometry that our own gates reject. Staged by
    /// tightening the floor rather than by editing the report, so the report
    /// stays internally honest and only the verdict is a lie.
    #[test]
    fn a_pass_our_own_gates_contradict_is_refused() {
        let config = GateConfig {
            min_risk_reward: Decimal::from(1000),
            ..GateConfig::default()
        };
        let err =
            authoritative_verdict(&stored_spec(), &honest_report("Pass"), &config).unwrap_err();
        assert_eq!(err.code(), "pass_contradicted");
        let GateRefusal::PassContradicted { violations } = err else {
            unreachable!()
        };
        assert!(!violations.is_empty(), "a refusal must name what failed");
    }

    /// The asymmetry. Same impossible threshold would fail a `Pass`, but a
    /// submitted `Fail` is trusted — core-api cannot contradict it and has no
    /// reason to, since a Fail approves nothing.
    #[test]
    fn a_submitted_fail_is_trusted() {
        let config = GateConfig {
            min_risk_reward: Decimal::from(1000),
            ..GateConfig::default()
        };
        assert_eq!(
            authoritative_verdict(&stored_spec(), &honest_report("Fail"), &config),
            Ok(Verdict::Fail)
        );
        assert_eq!(
            authoritative_verdict(
                &stored_spec(),
                &honest_report("Fail"),
                &GateConfig::default()
            ),
            Ok(Verdict::Fail),
            "a Fail may rest on backtest evidence core-api cannot reproduce"
        );
    }

    /// **The compatibility guarantee.** Everything else here feeds the gate a
    /// hand-built body; this feeds it the real producer's wire shape — a full
    /// `promotion::report::PromotionReport`, whose `gate` field is
    /// `#[serde(flatten)]`ed, which is what puts `recomputed`/`stated`/
    /// `verdict` at the top level where this gate looks for them.
    ///
    /// If this ever fails, `tools/promote --submit` and `agent-runner` are
    /// broken in production, and no other test in this file would notice.
    #[test]
    fn a_real_producer_report_is_accepted() {
        use promotion::report::{BacktestSummary, PromotionReport};

        let spec = contracts::spec::parse_any(&stored_spec().to_string()).unwrap();
        let recomputed = geometry::recompute(&spec);
        let gate_report = check::check(recomputed, None, &GateConfig::default());
        assert_eq!(
            gate_report.verdict,
            Verdict::Pass,
            "fixture precondition: the example spec passes its own gates"
        );

        let report = PromotionReport {
            spec_id: "btc-reversion-v1".to_string(),
            version: Some(1),
            backtest: BacktestSummary {
                sharpe: Decimal::new(131, 2),
                max_drawdown_pct: Decimal::new(72, 3),
                total_return_pct: Decimal::new(184, 3),
                num_trades: 42,
            },
            gate: gate_report,
        };

        let wire = serde_json::to_value(&report).unwrap();
        assert!(
            wire.get("recomputed").is_some(),
            "the flatten must put `recomputed` at the top level, where the gate reads it"
        );
        assert_eq!(
            authoritative_verdict(&stored_spec(), &wire, &GateConfig::default()),
            Ok(Verdict::Pass)
        );
    }

    #[test]
    fn a_body_with_no_verdict_is_refused() {
        let err =
            authoritative_verdict(&stored_spec(), &json!({}), &GateConfig::default()).unwrap_err();
        assert_eq!(err.code(), "no_verdict");
    }

    /// A corrupt stored spec is a *server* fault, not the submitter's, and
    /// must be distinguishable so the handler does not answer 422.
    #[test]
    fn an_unparseable_stored_spec_is_its_own_refusal() {
        let err = authoritative_verdict(
            &json!({ "not": "a spec" }),
            &honest_report("Pass"),
            &GateConfig::default(),
        )
        .unwrap_err();
        assert_eq!(err.code(), "stored_spec_unparseable");
    }
}
