//! One scheduled-factory run of a brief: what agent-runner reports
//! (`POST /factory/runs`) and core-api stores and lists. It answers which
//! model and prompt wrote a strategy version, what the run cost, and why a
//! run that registered nothing did not. What the gate decided, and on what
//! numbers, stays with the version's promotion report.

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::run_fingerprint::RunFingerprint;

/// The longest `error` core-api stores; agent-runner cuts to it.
pub const MAX_ERROR_CHARS: usize = 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FactoryOutcome {
    /// The registry approved the version.
    Approved,
    /// The registry recorded the version and did not approve it.
    Rejected,
    /// Submission is disarmed: a spec was judged locally, nothing registered.
    DryRun,
    /// The run failed; `error` says how.
    Error,
    /// No bars for the instrument, so no model was called.
    NoBars,
}

impl FactoryOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::Rejected => "rejected",
            Self::DryRun => "dry_run",
            Self::Error => "error",
            Self::NoBars => "no_bars",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FactoryRun {
    /// The lineage the brief authors under. With `started_at_ns`, the run's
    /// identity: a repeated report is stored once.
    pub strategy_id: String,
    pub instrument_id: String,
    pub objective: String,
    pub started_at_ns: i64,
    pub finished_at_ns: i64,
    pub outcome: FactoryOutcome,
    /// The version registered. Absent on a run that failed, even if it failed
    /// after registering one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// A decimal string on the wire.
    pub cost_usd: Decimal,
    pub calls: u32,
    /// Absent when no model answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<RunFingerprint>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wire_shape_is_stable_and_money_is_a_string() {
        let run = FactoryRun {
            strategy_id: "spy-us-1a2b".into(),
            instrument_id: "SPY.US".into(),
            objective: "o".into(),
            started_at_ns: 1,
            finished_at_ns: 2,
            outcome: FactoryOutcome::DryRun,
            version: None,
            error: None,
            cost_usd: Decimal::new(125, 4),
            calls: 6,
            fingerprint: None,
        };
        let v = serde_json::to_value(&run).unwrap();
        assert_eq!(v["cost_usd"], "0.0125");
        assert_eq!(v["outcome"], run.outcome.as_str());
        assert!(v.get("version").is_none());
        assert_eq!(serde_json::from_value::<FactoryRun>(v).unwrap(), run);
    }
}
