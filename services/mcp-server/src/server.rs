//! The MCP server handler. Holds the downstream clients and hosts the tool
//! methods. Read tools live in `read_router`; action tools (Task 5) in
//! `action_router`. Zero trading logic — every tool is a thin translator.

use std::sync::Arc;

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{Implementation, ServerCapabilities, ServerInfo};
use rmcp::Json;
use rmcp::ServerHandler;
use rmcp::{tool, tool_handler, tool_router};
use sqlx::PgPool;

use crate::bars::bar_to_view;
use crate::core_client::CoreApiClient;
use crate::tools::action::*;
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

/// Decode a core-api response into a status-aware value: the body verbatim on
/// 2xx, or `{status, body}` on non-2xx so a downstream failure is never mistaken
/// for data. Shared by `passthrough` (single-call tools) and `get_portfolio`
/// (which merges two calls) so every tool honors the same "never a silent OK"
/// invariant.
pub async fn decode_status_aware(
    resp: reqwest::Response,
) -> Result<serde_json::Value, rmcp::ErrorData> {
    let status = resp.status();
    let body = resp
        .json::<serde_json::Value>()
        .await
        .map_err(|e| tool_err(format!("decode: {e}")))?;
    if status.is_success() {
        Ok(body)
    } else {
        Ok(serde_json::json!({ "status": status.as_u16(), "body": body }))
    }
}

/// Decode a core-api response; on non-2xx, surface its status + body so the MCP
/// client sees the real verdict (e.g. a 422 risk rejection), never a silent OK.
pub async fn passthrough(
    resp: reqwest::Response,
) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
    Ok(Json(decode_status_aware(resp).await?))
}

/// Every tool here forwards core-api's response body verbatim as
/// `Json<serde_json::Value>` — the shape is whatever core-api returns (an
/// object, or an array for list endpoints), not something this crate can fix
/// at compile time. `rmcp`'s `#[tool]` macro auto-derives an output schema
/// from the return type and requires it to declare `"type": "object"` at the
/// root (MCP spec); `serde_json::Value`'s auto-derived schema has no `type`
/// constraint at all, so the macro's eager schema check panics at
/// router-build time without this override. This permissive "any object"
/// schema (`{"type": "object"}`, no `properties` restriction) satisfies the
/// validity check without claiming a shape we can't guarantee.
fn passthrough_output_schema() -> std::sync::Arc<rmcp::model::JsonObject> {
    let mut obj = rmcp::model::JsonObject::new();
    obj.insert("type".to_string(), serde_json::json!("object"));
    std::sync::Arc::new(obj)
}

#[tool_router(router = read_router)]
impl Server {
    #[tool(
        name = "list_strategies",
        description = "List strategies, optional status filter",
        output_schema = passthrough_output_schema()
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

    #[tool(
        name = "get_strategy",
        description = "Get one strategy by id",
        output_schema = passthrough_output_schema()
    )]
    async fn get_strategy(
        &self,
        Parameters(p): Parameters<GetStrategyParams>,
    ) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        if !is_safe_path_segment(&p.id) {
            return Err(rmcp::ErrorData::invalid_params(
                "id must be a safe path segment (letters, digits, '.', '-')",
                None,
            ));
        }
        let resp = self
            .core
            .get(&format!("/strategies/{}", p.id))
            .await
            .map_err(|e| tool_err(format!("core-api: {e}")))?;
        passthrough(resp).await
    }

    #[tool(
        name = "list_promotions",
        description = "List promotions for a strategy id",
        output_schema = passthrough_output_schema()
    )]
    async fn list_promotions(
        &self,
        Parameters(p): Parameters<GetStrategyParams>,
    ) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        if !is_safe_path_segment(&p.id) {
            return Err(rmcp::ErrorData::invalid_params(
                "id must be a safe path segment (letters, digits, '.', '-')",
                None,
            ));
        }
        let resp = self
            .core
            .get(&format!("/strategies/{}/promotions", p.id))
            .await
            .map_err(|e| tool_err(format!("core-api: {e}")))?;
        passthrough(resp).await
    }

    #[tool(
        name = "list_positions",
        description = "Current broker positions",
        output_schema = passthrough_output_schema()
    )]
    async fn list_positions(&self) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let resp = self
            .core
            .get("/positions")
            .await
            .map_err(|e| tool_err(format!("core-api: {e}")))?;
        passthrough(resp).await
    }

    #[tool(
        name = "get_account",
        description = "Account equity snapshot",
        output_schema = passthrough_output_schema()
    )]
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
        description = "Positions + account equity merged",
        output_schema = passthrough_output_schema()
    )]
    async fn get_portfolio(&self) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let positions = decode_status_aware(
            self.core
                .get("/positions")
                .await
                .map_err(|e| tool_err(format!("core-api positions: {e}")))?,
        )
        .await?;
        let account = decode_status_aware(
            self.core
                .get("/account/equity")
                .await
                .map_err(|e| tool_err(format!("core-api equity: {e}")))?,
        )
        .await?;
        Ok(Json(merge_portfolio(positions, account)))
    }

    #[tool(
        name = "list_orders",
        description = "List OMS orders, optional status filter",
        output_schema = passthrough_output_schema()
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
        description = "Alpaca portfolio history (display-only)",
        output_schema = passthrough_output_schema()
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

    #[tool(
        name = "get_bars",
        description = "1m OHLCV bars from TimescaleDB",
        output_schema = passthrough_output_schema()
    )]
    async fn get_bars(
        &self,
        Parameters(p): Parameters<GetBarsParams>,
    ) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let pool = self
            .bars_pool
            .as_ref()
            .ok_or_else(|| tool_err("bars store unconfigured"))?;
        let span = p.span.as_deref().unwrap_or("1m");
        let bars = marketdata_store::fetch_bars(
            pool,
            &p.instrument_id,
            span,
            None,
            common::session::Session::Any,
            p.from_ns,
            p.to_ns,
        )
        .await
        .map_err(|e| tool_err(format!("bars: {e}")))?;
        let views: Vec<_> = bars.iter().map(bar_to_view).collect();
        Ok(Json(
            serde_json::to_value(views).map_err(|e| tool_err(format!("serialize: {e}")))?,
        ))
    }
}

#[tool_router(router = action_router)]
impl Server {
    #[tool(
        name = "submit_order",
        description = "Submit an order (risk gate runs in core-api)",
        output_schema = passthrough_output_schema()
    )]
    async fn submit_order(
        &self,
        Parameters(p): Parameters<SubmitOrderParams>,
    ) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let resp = self
            .core
            .post_json("/orders", &p.order)
            .await
            .map_err(|e| tool_err(format!("core-api: {e}")))?;
        passthrough(resp).await // surfaces 202 / 422-with-violations / 502 verbatim
    }

    #[tool(
        name = "close_position",
        description = "Close a position (side-aware cover in core-api)",
        output_schema = passthrough_output_schema()
    )]
    async fn close_position(
        &self,
        Parameters(p): Parameters<ClosePositionParams>,
    ) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        if !is_safe_path_segment(&p.instrument_id) {
            return Err(rmcp::ErrorData::invalid_params(
                "instrument_id must match the registry shape (letters, digits, '.', '-')",
                None,
            ));
        }
        let resp = self
            .core
            .post_json(
                &format!("/positions/{}/close", p.instrument_id),
                &serde_json::json!({}),
            )
            .await
            .map_err(|e| tool_err(format!("core-api: {e}")))?;
        passthrough(resp).await
    }

    #[tool(
        name = "cancel_all_orders",
        description = "Cancel all open orders",
        output_schema = passthrough_output_schema()
    )]
    async fn cancel_all_orders(&self) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let resp = self
            .core
            .post_json("/admin/orders/cancel-all", &serde_json::json!({}))
            .await
            .map_err(|e| tool_err(format!("core-api: {e}")))?;
        passthrough(resp).await
    }

    #[tool(
        name = "flatten_all",
        description = "Flatten all positions",
        output_schema = passthrough_output_schema()
    )]
    async fn flatten_all(&self) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let resp = self
            .core
            .post_json("/admin/positions/flatten-all", &serde_json::json!({}))
            .await
            .map_err(|e| tool_err(format!("core-api: {e}")))?;
        passthrough(resp).await
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Server {
    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(ServerCapabilities::builder().enable_tools().build()).with_server_info(
            Implementation::new("capybara-mcp-server", env!("CARGO_PKG_VERSION")),
        )
    }
}

impl Server {
    /// Read tools always; action tools ONLY when armed. An unarmed action tool
    /// is not in the router => not advertised, not callable.
    pub fn build_router(
        actions_enabled: bool,
    ) -> rmcp::handler::server::router::tool::ToolRouter<Self> {
        let mut router = Self::read_router();
        if actions_enabled {
            router += Self::action_router();
        }
        router
    }

    pub fn new(core: CoreApiClient, bars_pool: Option<Arc<PgPool>>, actions_enabled: bool) -> Self {
        Self {
            core,
            bars_pool,
            tool_router: Self::build_router(actions_enabled),
        }
    }

    pub fn tool_names(&self) -> Vec<String> {
        self.tool_router
            .list_all()
            .iter()
            .map(|t| t.name.to_string())
            .collect()
    }
}

#[cfg(test)]
mod arming_tests {
    use super::*;

    fn test_server(actions: bool) -> Server {
        let core = crate::core_client::CoreApiClient::new("http://x".into(), "t".into());
        Server::new(core, None, actions)
    }

    #[test]
    fn actions_absent_when_disarmed() {
        let names = test_server(false).tool_names();
        assert!(names.iter().any(|n| n == "list_positions"));
        assert!(
            !names.iter().any(|n| n == "submit_order"),
            "submit_order must NOT be advertised when disarmed"
        );
    }

    #[test]
    fn actions_present_when_armed() {
        let names = test_server(true).tool_names();
        assert!(names.iter().any(|n| n == "submit_order"));
        assert!(names.iter().any(|n| n == "flatten_all"));
    }
}
