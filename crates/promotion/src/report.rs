//! The full promotion report: geometry (`crate::check`) + backtest metrics
//! merged into one `GateReport`, plus spec identity. This is the wire
//! contract between any promoter (`tools/promote`, `agent-runner`'s
//! `factory_run`) and the registry's
//! `POST /strategies/{id}/versions/{v}/promotion`. Lifted here (Phase 4
//! slice Q) from `tools/promote/src/report.rs` so `agent-runner` can build
//! the identical wire shape without depending on `tools/promote` — the JSON
//! shape is byte-identical to the pre-lift type (see the golden test
//! below). `crates/promotion` still has no dependency on
//! `tools/backtester`: the caller maps `backtester::Metrics` into
//! `BacktestSummary` at the call site, exactly like `check::BacktestThresholds`.

use crate::check::GateReport;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// `Deserialize` is added (the rest of this module stays write-only,
/// `Serialize`-only) specifically so a reader can parse `report->'backtest'`
/// jsonb back into this type — e.g. `services/core-api`'s `GET /leaderboard`,
/// which reads promotion reports it never wrote in-process. Purely additive:
/// does not change the `Serialize` wire shape locked by the golden test
/// below.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BacktestSummary {
    pub sharpe: Decimal,
    pub max_drawdown_pct: Decimal,
    pub total_return_pct: Decimal,
    pub num_trades: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PromotionReport {
    pub spec_id: String,
    /// The registry version this report is FOR, if known. Unset when
    /// running the gate offline before ever registering the spec; required
    /// when submitting to a specific `(id, version)`.
    pub version: Option<i32>,
    pub backtest: BacktestSummary,
    #[serde(flatten)]
    pub gate: GateReport,
}

impl PromotionReport {
    /// Serialize to pretty JSON — mirrors `backtester::Report::to_json`'s
    /// never-panic-in-practice convention (an all-Decimal/String/Vec/enum
    /// struct with no non-string map keys and no floats).
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check::Verdict;
    use crate::geometry::RecomputedMetrics;

    fn fixture_report() -> PromotionReport {
        PromotionReport {
            spec_id: "promote-golden".to_string(),
            version: Some(1),
            backtest: BacktestSummary {
                sharpe: Decimal::ONE,
                max_drawdown_pct: Decimal::ZERO,
                total_return_pct: Decimal::from(10),
                num_trades: 1,
            },
            gate: GateReport {
                recomputed: RecomputedMetrics {
                    risk_reward: Some(Decimal::new(137, 2)),
                    max_loss_per_position_pct: Some(Decimal::ONE),
                    gross_exposure_fraction: Some(Decimal::new(125, 2)),
                    max_gross_exposure_cap: Decimal::ONE,
                    daily_loss_kill_pct: Decimal::from(50),
                    max_drawdown_kill_pct: Decimal::from(50),
                    dca_exposure_usd: None,
                },
                stated: None,
                violations: vec![],
                verdict: Verdict::Pass,
            },
        }
    }

    /// Locks the wire shape this type serializes to — the exact contract
    /// `services/core-api`'s `strategy_registry::db::Verdict::from_report_json`
    /// and `tools/promote`'s pre-lift `PromotionReport` both depend on. If
    /// this ever changes shape, this test breaks loudly instead of every
    /// call site quietly drifting.
    #[test]
    fn promotion_report_serializes_to_the_locked_wire_shape() {
        let json = fixture_report().to_json().unwrap();
        let expected = r#"{
  "spec_id": "promote-golden",
  "version": 1,
  "backtest": {
    "sharpe": "1",
    "max_drawdown_pct": "0",
    "total_return_pct": "10",
    "num_trades": 1
  },
  "recomputed": {
    "risk_reward": "1.37",
    "max_loss_per_position_pct": "1",
    "gross_exposure_fraction": "1.25",
    "max_gross_exposure_cap": "1",
    "daily_loss_kill_pct": "50",
    "max_drawdown_kill_pct": "50",
    "dca_exposure_usd": null
  },
  "stated": null,
  "violations": [],
  "verdict": "Pass"
}"#;
        assert_eq!(json, expected);
    }

    #[test]
    fn promotion_report_round_trips_deterministically() {
        let a = fixture_report().to_json().unwrap();
        let b = fixture_report().to_json().unwrap();
        assert_eq!(a, b);
    }
}
