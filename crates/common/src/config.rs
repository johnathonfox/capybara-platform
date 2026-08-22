//! Env-driven configuration. No config constants live in code (CLAUDE.md):
//! every knob is an env var with a dev-safe default, overridden per overlay.
use std::net::SocketAddr;

/// Read a string env var, or fall back to `default`.
pub fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

/// Parse an env var into `T`, falling back to `default` if unset or unparseable.
pub fn env_parse<T: std::str::FromStr>(key: &str, default: T) -> T {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// Parse an optional env var into `Some(T)`, or `None` if unset or
/// unparseable. Distinct from [`env_parse`]: here "absent" is a meaningful
/// value the caller acts on, not a hole to fill with a default.
pub fn env_parse_opt<T: std::str::FromStr>(key: &str) -> Option<T> {
    std::env::var(key).ok().and_then(|v| v.parse().ok())
}

/// Address the service health/metrics server binds to (`BIND_ADDR`).
pub fn bind_addr() -> SocketAddr {
    env_or("BIND_ADDR", "0.0.0.0:8080")
        .parse()
        .expect("BIND_ADDR must be host:port")
}
