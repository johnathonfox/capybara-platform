//! Env-driven config. Secrets (MCP_API_TOKEN, BOT_SERVICE_TOKEN) are read but
//! NEVER logged. Fail-closed posture is enforced by the caller (main): missing
//! required tokens => health-only, warn naming the var (not the value).

use common::config::env_or;

#[derive(Clone)]
pub struct McpConfig {
    pub core_api_url: String,
    pub actions_enabled: bool,
    /// Bearer required on the MCP endpoint. `None` => serve health only.
    pub api_token: Option<String>,
    /// Bearer sent to core-api. `None` => serve health only.
    pub bot_service_token: Option<String>,
}

/// Redacting `Debug`: prints only whether each bearer is present, never its
/// value, so a stray `debug!("{cfg:?}")` in a later task can't leak a token.
impl std::fmt::Debug for McpConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpConfig")
            .field("core_api_url", &self.core_api_url)
            .field("actions_enabled", &self.actions_enabled)
            .field("api_token", &self.api_token.as_ref().map(|_| "<redacted>"))
            .field(
                "bot_service_token",
                &self.bot_service_token.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

fn env_bool(key: &str, default: bool) -> bool {
    match std::env::var(key) {
        Ok(v) => matches!(v.trim().to_lowercase().as_str(), "1" | "true" | "yes"),
        Err(_) => default,
    }
}

fn non_empty(v: Option<String>) -> Option<String> {
    v.filter(|s| !s.trim().is_empty())
}

impl McpConfig {
    pub fn from_env() -> Self {
        Self {
            core_api_url: env_or("CORE_API_URL", "http://localhost:8080"),
            actions_enabled: env_bool("MCP_ACTIONS_ENABLED", false),
            api_token: non_empty(std::env::var("MCP_API_TOKEN").ok()),
            bot_service_token: non_empty(std::env::var("BOT_SERVICE_TOKEN").ok()),
        }
    }

    /// The MCP endpoint can only serve when both bearer tokens are present.
    pub fn can_serve_mcp(&self) -> bool {
        self.api_token.is_some() && self.bot_service_token.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(api: Option<&str>, bot: Option<&str>) -> McpConfig {
        McpConfig {
            core_api_url: "http://x".into(),
            actions_enabled: false,
            api_token: api.map(|s| s.to_string()),
            bot_service_token: bot.map(|s| s.to_string()),
        }
    }

    #[test]
    fn cannot_serve_mcp_without_both_tokens() {
        assert!(!cfg(None, None).can_serve_mcp());
        assert!(!cfg(Some("a"), None).can_serve_mcp());
        assert!(!cfg(None, Some("b")).can_serve_mcp());
        assert!(cfg(Some("a"), Some("b")).can_serve_mcp());
    }
}
