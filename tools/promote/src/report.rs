//! The full promotion report `tools/promote` assembles: geometry
//! (`crates/promotion`) + backtest metrics (`tools/backtester`) merged into
//! one `GateReport`, plus spec identity. This is what `--out` writes and
//! (Task 8) `--submit` POSTs to core-api's
//! `POST /strategies/{id}/versions/{v}/promotion`.

use promotion::check::GateReport;
use rust_decimal::Decimal;
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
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
    /// (Task 8) when `--submit`ting to a specific `(id, version)`.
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
