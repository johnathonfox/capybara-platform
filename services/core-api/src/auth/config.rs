//! Env-driven auth config. Secure by default: AUTH_ENABLED and COOKIE_SECURE
//! both default true. No config constants in code (CLAUDE.md).

use common::config::{env_or, env_parse};

const NS_PER_SEC: i64 = 1_000_000_000;

#[derive(Clone)]
pub struct AuthConfig {
    pub enabled: bool,
    pub session_ttl_ns: i64,
    pub cookie_secure: bool,
    pub rate_max: u32,
    pub rate_window_ns: i64,
    pub csrf_exempt_prefixes: Vec<String>,
    /// The bot-runtime service bearer secret. `None`/unset disables the
    /// service-token auth path entirely (see `session::require_auth`).
    pub bot_service_token: Option<String>,
}

pub(crate) fn parse_prefixes(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

impl AuthConfig {
    pub fn from_env() -> Self {
        let ttl_secs: i64 = env_parse("SESSION_TTL_SECS", 43_200);
        let window_secs: i64 = env_parse("AUTH_RATE_WINDOW_SECS", 60);
        Self {
            enabled: env_parse("AUTH_ENABLED", true),
            session_ttl_ns: ttl_secs.saturating_mul(NS_PER_SEC),
            cookie_secure: env_parse("COOKIE_SECURE", true),
            rate_max: env_parse("AUTH_RATE_MAX", 5u32),
            rate_window_ns: window_secs.saturating_mul(NS_PER_SEC),
            csrf_exempt_prefixes: parse_prefixes(&env_or("CSRF_EXEMPT_PREFIXES", "")),
            bot_service_token: std::env::var("BOT_SERVICE_TOKEN")
                .ok()
                .filter(|s| !s.is_empty()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_prefix_list() {
        assert_eq!(parse_prefixes(""), Vec::<String>::new());
        assert_eq!(
            parse_prefixes("/a/, /b/"),
            vec!["/a/".to_string(), "/b/".to_string()]
        );
        assert_eq!(parse_prefixes(" , "), Vec::<String>::new());
    }
}
