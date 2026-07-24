//! MCP server: a thin, deterministic translator exposing the platform's read +
//! gated-action surface over MCP (Streamable-HTTP). Tools land in Tasks 4-6;
//! this boot serves health/metrics and logs its posture.

use mcp_server::config::McpConfig;
use mcp_server::core_client::CoreApiClient;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();

    let cfg = McpConfig::from_env();
    if !cfg.can_serve_mcp() {
        tracing::warn!(
            "MCP endpoint disabled: set MCP_API_TOKEN and BOT_SERVICE_TOKEN to enable (serving health only)"
        );
    }
    tracing::info!(actions_enabled = cfg.actions_enabled, "mcp-server posture");

    // Built whenever both bearer tokens are present; held for Task 6's MCP
    // router to consume as shared state. Not wired to any route yet.
    let _core_client = match (&cfg.api_token, &cfg.bot_service_token) {
        (Some(_), Some(bot_token)) => Some(CoreApiClient::new(
            cfg.core_api_url.clone(),
            bot_token.clone(),
        )),
        _ => None,
    };

    // Task 6 merges the MCP router here; for now, health/metrics only.
    common::run_service("mcp-server", axum::Router::new()).await
}
