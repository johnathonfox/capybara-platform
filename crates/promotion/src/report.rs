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
    /// How the closed trades ended. ADDITIVE, and `serde(default)` is
    /// load-bearing rather than tidy: every promotion report written before
    /// 2026-09-09 lacks this key, and `core-api`'s `parse_backtest` swallows a
    /// deserialize failure with `.ok()` — so a REQUIRED field here would
    /// silently drop every historical strategy off `GET /leaderboard` rather
    /// than fail loudly. Old rows read as all-zero, which `total()` vs
    /// `num_trades` distinguishes from a genuine zero-trade run.
    #[serde(default)]
    pub exits: ExitCounts,
}

/// Mirror of `backtester::metrics::ExitCounts`, duplicated deliberately:
/// `crates/promotion` depends on neither `tools/backtester` nor
/// `spec-engine` (where `ExitReason` lives), and the caller maps at the call
/// site — the same arrangement `check::BacktestThresholds` already uses. The
/// field names are the wire contract and must stay in step with the
/// backtester's copy; `agent-runner`'s mapping is exhaustive by construction,
/// so adding a variant there fails to compile here until it is added.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ExitCounts {
    #[serde(default)]
    pub stop_loss: u32,
    #[serde(default)]
    pub trailing_stop: u32,
    #[serde(default)]
    pub take_profit: u32,
    #[serde(default)]
    pub time_stop: u32,
    #[serde(default)]
    pub signal: u32,
}

impl ExitCounts {
    /// Total tallied. Equals `num_trades` for a report written since exits
    /// were recorded; a zero total beside a non-zero `num_trades` means the
    /// report predates the field, NOT that no trade closed.
    pub fn total(&self) -> u32 {
        self.stop_loss + self.trailing_stop + self.take_profit + self.time_stop + self.signal
    }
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
                exits: ExitCounts {
                    stop_loss: 0,
                    trailing_stop: 0,
                    take_profit: 1,
                    time_stop: 0,
                    signal: 0,
                },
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

    /// SHAPE CHANGED 2026-09-09, additively: `backtest.exits` was appended so
    /// a stored report says HOW trades ended, not just how many. Readers are
    /// unaffected — the field is `serde(default)`, so reports written before
    /// that date still parse (all-zero). This test failing is the intended
    /// alarm for any further change.
    ///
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
    "num_trades": 1,
    "exits": {
      "stop_loss": 0,
      "trailing_stop": 0,
      "take_profit": 1,
      "time_stop": 0,
      "signal": 0
    }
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

    /// THE compatibility guarantee. The JSON below is a VERBATIM
    /// `report->'backtest'` row captured from the live k3d promotions table on
    /// 2026-09-09 — a real stored report, not a hand-written approximation,
    /// per the standing rule that fixtures are captured wire frames. 735 rows
    /// in that table have no `exits` key.
    ///
    /// It must still deserialize, because
    /// `core-api::leaderboard::parse_backtest` swallows a failure with `.ok()`
    /// and simply leaves the strategy unranked. A required field here would
    /// therefore make every historical strategy vanish from the leaderboard
    /// SILENTLY rather than erroring — the failure mode this repo keeps
    /// finding. Zeroed exits are distinguishable from a real zero-trade run by
    /// comparing `total()` against `num_trades`.
    #[test]
    fn a_real_pre_exits_report_row_still_deserializes() {
        let captured = r#"{
    "sharpe": "-0.2383705569648038782840425347",
    "num_trades": 32,
    "max_drawdown_pct": "4.730648351079836474711467800",
    "total_return_pct": "-1.409021751369194549905600"
}"#;
        let parsed: BacktestSummary =
            serde_json::from_str(captured).expect("a stored pre-exits report must still parse");
        assert_eq!(parsed.num_trades, 32);
        assert_eq!(parsed.exits, ExitCounts::default());
        // The tell that this is a legacy row rather than a zero-trade run:
        // trades were recorded, but none are attributed to a reason.
        assert_eq!(parsed.exits.total(), 0);
        assert_ne!(parsed.exits.total(), parsed.num_trades);
    }

    /// A report written now round-trips its exit tally intact.
    #[test]
    fn exits_survive_a_serialize_deserialize_round_trip() {
        let json = serde_json::to_string(&fixture_report().backtest).unwrap();
        let back: BacktestSummary = serde_json::from_str(&json).unwrap();
        assert_eq!(back.exits.take_profit, 1);
        assert_eq!(back.exits.total(), back.num_trades);
    }

    #[test]
    fn promotion_report_round_trips_deterministically() {
        let a = fixture_report().to_json().unwrap();
        let b = fixture_report().to_json().unwrap();
        assert_eq!(a, b);
    }
}
