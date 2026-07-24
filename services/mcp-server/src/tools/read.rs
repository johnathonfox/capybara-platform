//! Read-tool parameter shapes (JsonSchema for MCP advertisement) and pure
//! helpers that don't need a live downstream.
use rmcp::schemars;
use serde::Deserialize;

#[derive(Debug, Deserialize, schemars::JsonSchema, Default)]
pub struct GetStrategyParams {
    /// Strategy id.
    pub id: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema, Default)]
pub struct ListStrategiesParams {
    /// Optional status filter passed through to core-api.
    pub status: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema, Default)]
pub struct GetBarsParams {
    pub instrument_id: String,
    /// Bar span, e.g. "1m". Defaults to "1m".
    pub span: Option<String>,
    pub from_ns: i64,
    pub to_ns: i64,
}

#[derive(Debug, Deserialize, schemars::JsonSchema, Default)]
pub struct ListOrdersParams {
    pub status: Option<String>,
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema, Default)]
pub struct PortfolioHistoryParams {
    pub period: Option<String>,
    pub timeframe: Option<String>,
}

/// Merge core-api `/positions` (array) + `/account/equity` (object) into one
/// portfolio object. Pure — the two JSON bodies come from the caller.
pub fn merge_portfolio(
    positions: serde_json::Value,
    account: serde_json::Value,
) -> serde_json::Value {
    serde_json::json!({ "positions": positions, "account": account })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_portfolio_nests_both_payloads() {
        let pos = serde_json::json!([{ "instrument_id": "BTC-USD.X", "qty": "0.001" }]);
        let acct = serde_json::json!({ "equity": "100000", "last_equity": "99000" });
        let merged = merge_portfolio(pos.clone(), acct.clone());
        assert_eq!(merged["positions"], pos);
        assert_eq!(merged["account"]["equity"], "100000");
    }
}
