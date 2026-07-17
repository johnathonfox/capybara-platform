//! The backtest's output: metrics + equity curve + trade log, serialized to
//! JSON. Assembled from `engine::BacktestOutput` + `metrics::compute` —
//! this module owns only the `Report` struct and its `to_json` writer.

use rust_decimal::Decimal;
use serde::Serialize;
use spec_engine::HaltReason;

use crate::engine::{BacktestOutput, EquityPoint};
use crate::metrics::{self, Metrics};
use crate::portfolio::{SimPosition, Trade};

#[derive(Debug, Clone, PartialEq, Serialize)]
#[allow(dead_code)]
pub struct Report {
    pub spec_id: String,
    pub starting_capital: Decimal,
    pub final_equity: Decimal,
    pub metrics: Metrics,
    pub equity_curve: Vec<EquityPoint>,
    pub trades: Vec<Trade>,
    pub open_position: Option<SimPosition>,
    pub halted: Option<HaltReason>,
}

impl Report {
    #[allow(dead_code)]
    pub fn from_output(spec_id: &str, starting_capital: Decimal, output: BacktestOutput) -> Self {
        let final_equity = output
            .equity_curve
            .last()
            .map(|p| p.equity)
            .unwrap_or(starting_capital);
        let metrics = metrics::compute(starting_capital, &output.equity_curve, &output.trades);
        Self {
            spec_id: spec_id.to_string(),
            starting_capital,
            final_equity,
            metrics,
            equity_curve: output.equity_curve,
            trades: output.trades,
            open_position: output.open_position,
            halted: output.halted,
        }
    }

    /// Serialize to pretty JSON. `serde_json::to_string_pretty` on this
    /// `Serialize`-derived, all-Decimal/String/Vec struct cannot fail in
    /// practice (no non-string map keys, no floats) — the signature stays
    /// `Result` rather than panicking, matching
    /// `contracts::spec::parse_and_validate`'s never-panic convention.
    #[allow(dead_code)]
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_output_computes_final_equity_and_metrics_and_serializes_to_json() {
        let output = BacktestOutput {
            equity_curve: vec![
                EquityPoint {
                    ts_ns: 0,
                    equity: Decimal::from(1000),
                },
                EquityPoint {
                    ts_ns: 1,
                    equity: Decimal::from(1100),
                },
            ],
            trades: vec![],
            open_position: None,
            halted: None,
        };

        let report = Report::from_output("test-spec", Decimal::from(1000), output);

        assert_eq!(report.spec_id, "test-spec");
        assert_eq!(report.starting_capital, Decimal::from(1000));
        assert_eq!(report.final_equity, Decimal::from(1100));
        assert_eq!(report.metrics.total_return_pct, Decimal::from(10));
        assert_eq!(report.halted, None);

        let json = report.to_json().unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["spec_id"], "test-spec");
        assert_eq!(value["metrics"]["total_return_pct"], "10.00");
    }

    #[test]
    fn from_output_defaults_final_equity_to_starting_capital_on_an_empty_curve() {
        let output = BacktestOutput {
            equity_curve: vec![],
            trades: vec![],
            open_position: None,
            halted: None,
        };
        let report = Report::from_output("empty", Decimal::from(500), output);
        assert_eq!(report.final_equity, Decimal::from(500));
    }
}
