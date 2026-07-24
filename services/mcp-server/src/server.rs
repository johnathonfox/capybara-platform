//! The MCP server handler. Holds the downstream clients and hosts the tool
//! methods. Read tools live in `read_router`; action tools (Task 5) in
//! `action_router`. Zero trading logic — every tool is a thin translator.

use std::sync::Arc;

use rmcp::handler::server::wrapper::Parameters;
use rmcp::Json;
use rmcp::{tool, tool_router};
use sqlx::PgPool;

use crate::bars::bar_to_view;
use crate::core_client::CoreApiClient;
use crate::tools::read::*;

#[derive(Clone)]
pub struct Server {
    pub core: CoreApiClient,
    /// TimescaleDB pool for the bars tool; None if unconfigured/unreachable.
    pub bars_pool: Option<Arc<PgPool>>,
    pub tool_router: rmcp::handler::server::router::tool::ToolRouter<Self>,
}

// `pub`, not private: nothing constructs a `Server` (and thus never calls the
// `#[tool]`-annotated methods that reference these) until Task 5/6 wires up
// `Server::new()` + the combined router. The `#[tool]` macro's generated
// method wrappers are exempt from `dead_code` on their own, but that doesn't
// propagate liveness to plain helpers only reachable through them. Matching
// the lib-crate convention established in Task 3 (pub items in a lib crate
// are presumed part of the API surface and so skip the dead_code lint) is
// the correct fix here, not `#[allow(dead_code)]` (no precedent for that
// attribute in this repo).
pub fn tool_err(msg: impl Into<String>) -> rmcp::ErrorData {
    rmcp::ErrorData::internal_error(msg.into(), None)
}

/// Decode a core-api response; on non-2xx, surface its status + body so the MCP
/// client sees the real verdict (e.g. a 422 risk rejection), never a silent OK.
pub async fn passthrough(
    resp: reqwest::Response,
) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
    let status = resp.status();
    let body = resp
        .json::<serde_json::Value>()
        .await
        .map_err(|e| tool_err(format!("decode: {e}")))?;
    if status.is_success() {
        Ok(Json(body))
    } else {
        Ok(Json(
            serde_json::json!({ "status": status.as_u16(), "body": body }),
        ))
    }
}

#[tool_router(router = read_router)]
impl Server {
    #[tool(
        name = "list_strategies",
        description = "List strategies, optional status filter"
    )]
    async fn list_strategies(
        &self,
        Parameters(p): Parameters<ListStrategiesParams>,
    ) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let query: Vec<(&str, String)> = p.status.map(|s| vec![("status", s)]).unwrap_or_default();
        let resp = self
            .core
            .get_with_query("/strategies", &query)
            .await
            .map_err(|e| tool_err(format!("core-api: {e}")))?;
        passthrough(resp).await
    }

    #[tool(name = "get_strategy", description = "Get one strategy by id")]
    async fn get_strategy(
        &self,
        Parameters(p): Parameters<GetStrategyParams>,
    ) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let resp = self
            .core
            .get(&format!("/strategies/{}", p.id))
            .await
            .map_err(|e| tool_err(format!("core-api: {e}")))?;
        passthrough(resp).await
    }

    #[tool(
        name = "list_promotions",
        description = "List promotions for a strategy id"
    )]
    async fn list_promotions(
        &self,
        Parameters(p): Parameters<GetStrategyParams>,
    ) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let resp = self
            .core
            .get(&format!("/strategies/{}/promotions", p.id))
            .await
            .map_err(|e| tool_err(format!("core-api: {e}")))?;
        passthrough(resp).await
    }

    #[tool(name = "list_positions", description = "Current broker positions")]
    async fn list_positions(&self) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let resp = self
            .core
            .get("/positions")
            .await
            .map_err(|e| tool_err(format!("core-api: {e}")))?;
        passthrough(resp).await
    }

    #[tool(name = "get_account", description = "Account equity snapshot")]
    async fn get_account(&self) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let resp = self
            .core
            .get("/account/equity")
            .await
            .map_err(|e| tool_err(format!("core-api: {e}")))?;
        passthrough(resp).await
    }

    #[tool(
        name = "get_portfolio",
        description = "Positions + account equity merged"
    )]
    async fn get_portfolio(&self) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let positions = self
            .core
            .get("/positions")
            .await
            .map_err(|e| tool_err(format!("core-api positions: {e}")))?
            .json::<serde_json::Value>()
            .await
            .map_err(|e| tool_err(format!("decode positions: {e}")))?;
        let account = self
            .core
            .get("/account/equity")
            .await
            .map_err(|e| tool_err(format!("core-api equity: {e}")))?
            .json::<serde_json::Value>()
            .await
            .map_err(|e| tool_err(format!("decode equity: {e}")))?;
        Ok(Json(merge_portfolio(positions, account)))
    }

    #[tool(
        name = "list_orders",
        description = "List OMS orders, optional status filter"
    )]
    async fn list_orders(
        &self,
        Parameters(p): Parameters<ListOrdersParams>,
    ) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let mut query: Vec<(&str, String)> = Vec::new();
        if let Some(s) = p.status {
            query.push(("status", s));
        }
        if let Some(l) = p.limit {
            query.push(("limit", l.to_string()));
        }
        let resp = self
            .core
            .get_with_query("/orders", &query)
            .await
            .map_err(|e| tool_err(format!("core-api: {e}")))?;
        passthrough(resp).await
    }

    #[tool(
        name = "get_portfolio_history",
        description = "Alpaca portfolio history (display-only)"
    )]
    async fn get_portfolio_history(
        &self,
        Parameters(p): Parameters<PortfolioHistoryParams>,
    ) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let mut query: Vec<(&str, String)> = Vec::new();
        if let Some(x) = p.period {
            query.push(("period", x));
        }
        if let Some(x) = p.timeframe {
            query.push(("timeframe", x));
        }
        let resp = self
            .core
            .get_with_query("/account/portfolio-history", &query)
            .await
            .map_err(|e| tool_err(format!("core-api: {e}")))?;
        passthrough(resp).await
    }

    #[tool(name = "get_bars", description = "1m OHLCV bars from TimescaleDB")]
    async fn get_bars(
        &self,
        Parameters(p): Parameters<GetBarsParams>,
    ) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let pool = self
            .bars_pool
            .as_ref()
            .ok_or_else(|| tool_err("bars store unconfigured"))?;
        let span = p.span.as_deref().unwrap_or("1m");
        let bars = marketdata_store::fetch_bars(pool, &p.instrument_id, span, p.from_ns, p.to_ns)
            .await
            .map_err(|e| tool_err(format!("bars: {e}")))?;
        let views: Vec<_> = bars.iter().map(bar_to_view).collect();
        Ok(Json(
            serde_json::to_value(views).map_err(|e| tool_err(format!("serialize: {e}")))?,
        ))
    }
}
