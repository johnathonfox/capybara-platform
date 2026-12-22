//! MCP server: a thin, deterministic translator exposing the platform's read +
//! gated-action surface over MCP (Streamable-HTTP). `/mcp` is mounted only
//! when both bearer tokens are configured (fail closed); otherwise this boot
//! serves health/metrics only.

use std::sync::Arc;

use mcp_server::auth::{require_mcp_token, McpAuth};
use mcp_server::config::McpConfig;
use mcp_server::core_client::CoreApiClient;
use mcp_server::server::Server;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::{StreamableHttpServerConfig, StreamableHttpService};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();

    let cfg = McpConfig::from_env();
    tracing::info!(actions_enabled = cfg.actions_enabled, "mcp-server posture");

    let extra = if cfg.can_serve_mcp() {
        let core_token = cfg
            .core_token()
            .expect("checked by can_serve_mcp")
            .to_string();
        let api_token = cfg.api_token.clone().expect("checked by can_serve_mcp");

        let core = CoreApiClient::new(cfg.core_api_url.clone(), core_token);

        // Bars store is best-effort: unreachable => get_bars errors, the rest
        // of the service still serves.
        let bars_pool =
            match marketdata_store::connect(&marketdata_store::PgConfig::from_env()).await {
                Ok(pool) => Some(Arc::new(pool)),
                Err(e) => {
                    tracing::warn!(error = %e, "bars store unavailable; get_bars will error");
                    None
                }
            };

        let actions_enabled = cfg.actions_enabled;
        let mcp_service = StreamableHttpService::new(
            move || {
                Ok(Server::new(
                    core.clone(),
                    bars_pool.clone(),
                    actions_enabled,
                ))
            },
            Arc::new(LocalSessionManager::default()),
            StreamableHttpServerConfig::default().with_allowed_hosts(cfg.allowed_hosts.clone()),
        );

        let mcp_auth = McpAuth {
            token: Arc::new(api_token),
        };
        axum::Router::new().nest_service("/mcp", mcp_service).layer(
            axum::middleware::from_fn_with_state(mcp_auth, require_mcp_token),
        )
    } else {
        tracing::warn!(
            "MCP endpoint disabled: set MCP_API_TOKEN, and a core-api bearer (CORE_API_READ_TOKEN, or BOT_SERVICE_TOKEN for actions), to enable (serving health only)"
        );
        axum::Router::new()
    };

    common::run_service("mcp-server", extra).await
}
