//! Env-driven auth config. Secure by default: AUTH_ENABLED and COOKIE_SECURE
//! both default true. No config constants in code (CLAUDE.md).

use common::config::{env_or, env_parse};

use crate::capabilities::MODE_PAPER;

const NS_PER_SEC: i64 = 1_000_000_000;

#[derive(Clone)]
pub struct AuthConfig {
    pub enabled: bool,
    pub session_ttl_ns: i64,
    /// The session length when the operator ticks "Keep me signed in" at
    /// sign-in. `None` turns the option off: the box is not shown, and a login
    /// asking for it gets `session_ttl_ns`. See [`resolve_remember_ttl`].
    pub remember_ttl_ns: Option<i64>,
    pub cookie_secure: bool,
    pub rate_max: u32,
    pub rate_window_ns: i64,
    pub csrf_exempt_prefixes: Vec<String>,
    /// The bot-runtime service bearer secret. `None`/unset disables the
    /// service-token auth path entirely (see `session::require_auth`).
    pub bot_service_token: Option<String>,
    /// The read-only service bearer (`READ_SERVICE_TOKEN`): reads only,
    /// refused on every unsafe method (see `session::judge_bearer`).
    pub read_service_token: Option<String>,
    /// Whether `AUTH_DEV_BYPASS_MFA` was ASKED for. Not whether it applies —
    /// see [`resolve_mfa_bypass`], which is the only thing entitled to decide
    /// that, because the answer depends on which broker account this process
    /// is pointed at.
    pub mfa_bypass_requested: bool,
}

/// Whether the TOTP factor is actually skipped.
///
/// **A real authentication bypass, so it is deliberately not a plain env
/// read.** `AUTH_DEV_BYPASS_MFA=true` is a request, and this refuses it on any
/// deployment whose broker base is not the paper host — the same signal
/// `GET /capabilities` reports as `mode`. The failure mode this exists to
/// prevent is a dev flag surviving a copy-paste into a values file that has
/// live credentials, where nothing else in the system would object.
///
/// Password verification is untouched either way. This skips one factor, not
/// authentication.
pub fn resolve_mfa_bypass(requested: bool, mode: &str) -> bool {
    requested && mode == MODE_PAPER
}

/// `SESSION_REMEMBER_TTL_SECS` as a session length: zero or less turns the
/// "Keep me signed in" option off.
pub fn resolve_remember_ttl(secs: i64) -> Option<i64> {
    (secs > 0).then(|| secs.saturating_mul(NS_PER_SEC))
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
        // 30 days, operator request 2026-10-20. Opt-in per sign-in.
        let remember_secs: i64 = env_parse("SESSION_REMEMBER_TTL_SECS", 2_592_000);
        let window_secs: i64 = env_parse("AUTH_RATE_WINDOW_SECS", 60);
        Self {
            enabled: env_parse("AUTH_ENABLED", true),
            session_ttl_ns: ttl_secs.saturating_mul(NS_PER_SEC),
            remember_ttl_ns: resolve_remember_ttl(remember_secs),
            cookie_secure: env_parse("COOKIE_SECURE", true),
            rate_max: env_parse("AUTH_RATE_MAX", 5u32),
            rate_window_ns: window_secs.saturating_mul(NS_PER_SEC),
            csrf_exempt_prefixes: parse_prefixes(&env_or("CSRF_EXEMPT_PREFIXES", "")),
            bot_service_token: std::env::var("BOT_SERVICE_TOKEN")
                .ok()
                .filter(|s| !s.is_empty()),
            read_service_token: std::env::var("READ_SERVICE_TOKEN")
                .ok()
                .filter(|s| !s.is_empty()),
            // Secure by default, like `enabled` and `cookie_secure` above.
            mfa_bypass_requested: env_parse("AUTH_DEV_BYPASS_MFA", false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The guard, and the reason this is a function rather than an env read.
    #[test]
    fn the_mfa_bypass_is_refused_on_a_live_account_however_loudly_it_is_asked_for() {
        assert!(resolve_mfa_bypass(true, "paper"));
        assert!(!resolve_mfa_bypass(true, "live"));
    }

    #[test]
    fn the_mfa_bypass_is_off_unless_asked_for() {
        assert!(!resolve_mfa_bypass(false, "paper"));
        assert!(!resolve_mfa_bypass(false, "live"));
    }

    #[test]
    fn a_zero_or_negative_remember_ttl_turns_the_option_off() {
        assert_eq!(resolve_remember_ttl(0), None);
        assert_eq!(resolve_remember_ttl(-1), None);
        assert_eq!(
            resolve_remember_ttl(2_592_000),
            Some(2_592_000 * 1_000_000_000)
        );
    }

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
