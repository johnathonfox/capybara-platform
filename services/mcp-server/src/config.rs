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
    /// core-api's read-only bearer, refused there on every write. Used
    /// instead of the service token while the actions are off, so a server
    /// that advertises no action could not perform one either.
    pub read_token: Option<String>,
    /// Host names a client may call this service by (`MCP_ALLOWED_HOSTS`).
    pub allowed_hosts: Vec<String>,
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
            .field(
                "read_token",
                &self.read_token.as_ref().map(|_| "<redacted>"),
            )
            .field("allowed_hosts", &self.allowed_hosts)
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

/// The loopback names, always allowed, plus a comma-separated list. Never
/// empty: rmcp reads an empty list as "allow any host", which reopens DNS
/// rebinding.
fn hosts(extra: &str) -> Vec<String> {
    ["localhost", "127.0.0.1", "::1"]
        .into_iter()
        .chain(extra.split(',').map(str::trim).filter(|h| !h.is_empty()))
        .map(str::to_string)
        .collect()
}

impl McpConfig {
    pub fn from_env() -> Self {
        Self {
            core_api_url: env_or("CORE_API_URL", "http://localhost:8080"),
            actions_enabled: env_bool("MCP_ACTIONS_ENABLED", false),
            api_token: non_empty(std::env::var("MCP_API_TOKEN").ok()),
            bot_service_token: non_empty(std::env::var("BOT_SERVICE_TOKEN").ok()),
            read_token: non_empty(std::env::var("CORE_API_READ_TOKEN").ok()),
            allowed_hosts: hosts(&env_or("MCP_ALLOWED_HOSTS", "")),
        }
    }

    /// The bearer to present to core-api: the read-only one while the actions
    /// are off and it is set, else the service token.
    pub fn core_token(&self) -> Option<&str> {
        let read = self.read_token.as_deref().filter(|_| !self.actions_enabled);
        read.or(self.bot_service_token.as_deref())
    }

    /// The MCP endpoint can only serve with a bearer to require and one to
    /// present.
    pub fn can_serve_mcp(&self) -> bool {
        self.api_token.is_some() && self.core_token().is_some()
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
            read_token: None,
            allowed_hosts: hosts(""),
        }
    }

    #[test]
    fn cannot_serve_mcp_without_both_tokens() {
        assert!(!cfg(None, None).can_serve_mcp());
        assert!(!cfg(Some("a"), None).can_serve_mcp());
        assert!(!cfg(None, Some("b")).can_serve_mcp());
        assert!(cfg(Some("a"), Some("b")).can_serve_mcp());
    }

    /// Disarmed, the server holds a bearer core-api refuses on every write;
    /// armed, it needs the one that can.
    #[test]
    fn the_read_only_bearer_is_used_exactly_while_actions_are_off() {
        let mut c = cfg(Some("a"), Some("svc"));
        c.read_token = Some("ro".into());
        assert_eq!(c.core_token(), Some("ro"));
        c.actions_enabled = true;
        assert_eq!(c.core_token(), Some("svc"));
        c.bot_service_token = None;
        assert!(!c.can_serve_mcp(), "armed with only a read-only bearer");
        assert!(!format!("{c:?}").contains("ro\""));
    }

    #[test]
    fn the_host_list_is_never_empty() {
        assert_eq!(hosts("").len(), 3);
        assert_eq!(hosts(" , mcp-server ,").last().unwrap(), "mcp-server");
    }
}
