//! The MCP server handler. Holds the downstream clients and hosts the tool
//! methods. Read tools live in `read_router`; action tools (Task 5) in
//! `action_router`. Zero trading logic — every tool is a thin translator.

use std::sync::Arc;

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, Implementation, ServerCapabilities, ServerInfo};
use rmcp::{tool, tool_handler, tool_router};
use rmcp::{ErrorData, ServerHandler};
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
pub fn tool_err(msg: impl Into<String>) -> ErrorData {
    ErrorData::internal_error(msg.into(), None)
}

/// A successful body as the object MCP requires: `structuredContent` must be a
/// JSON object, so a list goes under `items`. Before 2026-12-22 lists were
/// sent bare, against the schema these tools declare, which a client that
/// checks it refuses.
pub fn as_object(body: serde_json::Value) -> serde_json::Value {
    match body {
        serde_json::Value::Object(_) => body,
        serde_json::Value::Array(_) => serde_json::json!({ "items": body }),
        other => serde_json::json!({ "value": other }),
    }
}

/// Read a core-api response: the body on 2xx, else `{status, body}` as the
/// error, so a refusal (a 422 risk rejection, say) is never mistaken for data.
/// A body that is not JSON (an empty 403) is kept as text.
pub async fn decode(
    resp: reqwest::Response,
) -> Result<Result<serde_json::Value, serde_json::Value>, ErrorData> {
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| tool_err(format!("core-api body: {e}")))?;
    match serde_json::from_str::<serde_json::Value>(&text) {
        Ok(body) if status.is_success() => Ok(Ok(body)),
        Ok(body) => Ok(Err(
            serde_json::json!({ "status": status.as_u16(), "body": body }),
        )),
        Err(e) if status.is_success() => Err(tool_err(format!("decode: {e}"))),
        Err(_) => Ok(Err(
            serde_json::json!({ "status": status.as_u16(), "body": text }),
        )),
    }
}

/// [`decode`] as a tool result: a refusal is marked as an error (`isError`)
/// and still carries core-api's own answer.
pub async fn passthrough(resp: reqwest::Response) -> Result<CallToolResult, ErrorData> {
    Ok(match decode(resp).await? {
        Ok(body) => CallToolResult::structured(as_object(body)),
        Err(refused) => CallToolResult::structured_error(refused),
    })
}

/// Every tool forwards core-api's body, whose shape this crate cannot fix at
/// compile time, so each declares "any object": MCP requires an object at the
/// root, and [`as_object`] makes it true.
pub fn object_output_schema() -> std::sync::Arc<rmcp::model::JsonObject> {
    let mut obj = rmcp::model::JsonObject::new();
    obj.insert("type".to_string(), serde_json::json!("object"));
    std::sync::Arc::new(obj)
}

impl Server {
    /// One core-api GET as a tool result.
    pub async fn read(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<CallToolResult, ErrorData> {
        let resp = self
            .core
            .get_with_query(path, query)
            .await
            .map_err(|e| tool_err(format!("core-api: {e}")))?;
        passthrough(resp).await
    }
}

#[tool_router(router = read_router)]
impl Server {
    #[tool(
        name = "list_strategies",
        description = "List strategies, optional status filter",
        output_schema = object_output_schema(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_strategies(
        &self,
        Parameters(p): Parameters<ListStrategiesParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let query: Vec<(&str, String)> = p.status.map(|s| vec![("status", s)]).unwrap_or_default();
        self.read("/strategies", &query).await
    }

    #[tool(
        name = "get_strategy",
        description = "Get one strategy by id",
        output_schema = object_output_schema(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_strategy(
        &self,
        Parameters(p): Parameters<GetStrategyParams>,
    ) -> Result<CallToolResult, ErrorData> {
        if !is_safe_path_segment(&p.id) {
            return Err(ErrorData::invalid_params(
                "id must be a safe path segment (letters, digits, '.', '-')",
                None,
            ));
        }
        self.read(&format!("/strategies/{}", p.id), &[]).await
    }

    #[tool(
        name = "list_promotions",
        description = "List promotions for a strategy id",
        output_schema = object_output_schema(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_promotions(
        &self,
        Parameters(p): Parameters<GetStrategyParams>,
    ) -> Result<CallToolResult, ErrorData> {
        if !is_safe_path_segment(&p.id) {
            return Err(ErrorData::invalid_params(
                "id must be a safe path segment (letters, digits, '.', '-')",
                None,
            ));
        }
        self.read(&format!("/strategies/{}/promotions", p.id), &[])
            .await
    }

    #[tool(
        name = "list_positions",
        description = "Current broker positions",
        output_schema = object_output_schema(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_positions(&self) -> Result<CallToolResult, ErrorData> {
        self.read("/positions", &[]).await
    }

    #[tool(
        name = "get_account",
        description = "Account equity snapshot",
        output_schema = object_output_schema(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_account(&self) -> Result<CallToolResult, ErrorData> {
        self.read("/account/equity", &[]).await
    }

    #[tool(
        name = "get_portfolio",
        description = "Positions + account equity merged",
        output_schema = object_output_schema(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_portfolio(&self) -> Result<CallToolResult, ErrorData> {
        let part = |path: &'static str| async move {
            let resp = self
                .core
                .get(path)
                .await
                .map_err(|e| tool_err(format!("core-api {path}: {e}")))?;
            decode(resp).await
        };
        let (positions, account) = (part("/positions").await?, part("/account/equity").await?);
        // Half an answer is still sent, and marked as an error.
        let whole = positions.is_ok() && account.is_ok();
        let either = |r: Result<_, _>| r.unwrap_or_else(|refused| refused);
        let merged = merge_portfolio(either(positions), either(account));
        Ok(if whole {
            CallToolResult::structured(merged)
        } else {
            CallToolResult::structured_error(merged)
        })
    }

    #[tool(
        name = "list_orders",
        description = "List OMS orders, optional status filter",
        output_schema = object_output_schema(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_orders(
        &self,
        Parameters(p): Parameters<ListOrdersParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let mut query: Vec<(&str, String)> = Vec::new();
        if let Some(s) = p.status {
            query.push(("status", s));
        }
        if let Some(l) = p.limit {
            query.push(("limit", l.to_string()));
        }
        self.read("/orders", &query).await
    }

    #[tool(
        name = "get_portfolio_history",
        description = "Alpaca portfolio history (display-only)",
        output_schema = object_output_schema(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_portfolio_history(
        &self,
        Parameters(p): Parameters<PortfolioHistoryParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let mut query: Vec<(&str, String)> = Vec::new();
        if let Some(x) = p.period {
            query.push(("period", x));
        }
        if let Some(x) = p.timeframe {
            query.push(("timeframe", x));
        }
        self.read("/account/portfolio-history", &query).await
    }

    #[tool(
        name = "get_bars",
        description = "1m OHLCV bars from TimescaleDB",
        output_schema = object_output_schema(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_bars(
        &self,
        Parameters(p): Parameters<GetBarsParams>,
    ) -> Result<CallToolResult, ErrorData> {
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
        let views = serde_json::to_value(views).map_err(|e| tool_err(format!("serialize: {e}")))?;
        Ok(CallToolResult::structured(as_object(views)))
    }
}

#[tool_router(router = action_router)]
impl Server {
    #[tool(
        name = "submit_order",
        description = "Submit an order (risk gate runs in core-api)",
        output_schema = object_output_schema(),
        annotations(read_only_hint = false, destructive_hint = true)
    )]
    async fn submit_order(
        &self,
        Parameters(p): Parameters<SubmitOrderParams>,
    ) -> Result<CallToolResult, ErrorData> {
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
        output_schema = object_output_schema(),
        annotations(read_only_hint = false, destructive_hint = true)
    )]
    async fn close_position(
        &self,
        Parameters(p): Parameters<ClosePositionParams>,
    ) -> Result<CallToolResult, ErrorData> {
        if !is_safe_path_segment(&p.instrument_id) {
            return Err(ErrorData::invalid_params(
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
        output_schema = object_output_schema(),
        annotations(read_only_hint = false, destructive_hint = true)
    )]
    async fn cancel_all_orders(&self) -> Result<CallToolResult, ErrorData> {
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
        output_schema = object_output_schema(),
        annotations(read_only_hint = false, destructive_hint = true)
    )]
    async fn flatten_all(&self) -> Result<CallToolResult, ErrorData> {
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
        let mut router = Self::read_router() + Self::research_router();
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

    /// Exactly the four action tools are not marked read-only: a client may
    /// run the others without asking, so a new tool must choose.
    #[test]
    fn only_the_action_tools_are_not_marked_read_only() {
        let mut acting: Vec<String> = Server::build_router(true)
            .list_all()
            .into_iter()
            .filter(|t| t.annotations.as_ref().and_then(|a| a.read_only_hint) != Some(true))
            .map(|t| t.name.to_string())
            .collect();
        acting.sort();
        assert_eq!(
            acting,
            [
                "cancel_all_orders",
                "close_position",
                "flatten_all",
                "submit_order"
            ]
        );
    }
}
