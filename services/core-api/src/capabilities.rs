//! `GET /capabilities` — what this deployment can actually do.
//!
//! Exists because `SUBMIT_ENABLED=false` unmounts the entire submission arm
//! (`main.rs`), so `GET /orders`, `GET /positions`, `GET /account/equity` and
//! every `/admin/*` route return 404 — indistinguishable, from a client, from
//! a broken deployment. This route is mounted unconditionally so a client can
//! tell "disarmed on purpose" from "something is wrong", and can show the
//! operator which broker the service is pointed at (CLAUDE.md #7: paper is
//! the default; live is a values-file promotion, never a code branch).
//!
//! Reports no hostnames, URLs, credentials, or counts — only three facts a
//! logged-in operator is entitled to.

use axum::{extract::State, response::IntoResponse, routing::get, Extension, Json, Router};

use crate::auth::session::AuthedUser;

pub const MODE_PAPER: &str = "paper";
pub const MODE_LIVE: &str = "live";

/// Alpaca's paper-trading REST host — the only host that yields `paper`.
const PAPER_HOST: &str = "paper-api.alpaca.markets";

/// Derive the operating mode from the configured Alpaca trading base URL.
///
/// Compares only the URL's **authority** (host, minus any userinfo and port),
/// so the paper host appearing in a path, query string, or userinfo cannot
/// flip the badge.
///
/// Fail-safe by construction: only an exact match on the paper host returns
/// `paper`. Anything unrecognized — a typo, a proxy, an empty string —
/// returns `live`, so an unknown deployment shows the operator the cautious
/// badge rather than falsely reassuring them.
pub fn mode_for(trading_base: &str) -> &'static str {
    let after_scheme = trading_base.splitn(2, "://").last().unwrap_or("");
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or("");
    let host = host_port.split(':').next().unwrap_or("");
    if host.eq_ignore_ascii_case(PAPER_HOST) {
        MODE_PAPER
    } else {
        MODE_LIVE
    }
}

/// Resolved at startup from the real routing outcome, not from the env var:
/// `SUBMIT_ENABLED=true` with missing broker dependencies still mounts an
/// empty router, and reporting `true` there would be the same lie this route
/// exists to prevent.
#[derive(Clone)]
pub struct CapabilitiesState {
    pub submit_enabled: bool,
    pub mode: &'static str,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Capabilities {
    pub submit_enabled: bool,
    pub admin_available: bool,
    pub mode: &'static str,
}

pub fn router(state: CapabilitiesState) -> Router {
    Router::new()
        .route("/capabilities", get(capabilities))
        .with_state(state)
}

/// `AuthedUser` is optional because this router is merged into the protected
/// surface, which is only wrapped by `require_auth` when `AUTH_ENABLED` is
/// on. With auth off there is no user to check a role against, so
/// `admin_available` tracks the routes' existence alone — which is the truth
/// in that configuration.
async fn capabilities(
    State(st): State<CapabilitiesState>,
    user: Option<Extension<AuthedUser>>,
) -> impl IntoResponse {
    let is_admin = user.map(|Extension(u)| u.role == "admin").unwrap_or(true);
    Json(Capabilities {
        submit_enabled: st.submit_enabled,
        admin_available: st.submit_enabled && is_admin,
        mode: st.mode,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_paper_host_is_paper() {
        assert_eq!(mode_for("https://paper-api.alpaca.markets"), MODE_PAPER);
        assert_eq!(mode_for("https://paper-api.alpaca.markets/v2"), MODE_PAPER);
        assert_eq!(
            mode_for("https://paper-api.alpaca.markets:443/v2"),
            MODE_PAPER
        );
        assert_eq!(mode_for("https://PAPER-API.ALPACA.MARKETS"), MODE_PAPER);
        assert_eq!(mode_for("paper-api.alpaca.markets"), MODE_PAPER);
    }

    #[test]
    fn the_production_host_is_live() {
        assert_eq!(mode_for("https://api.alpaca.markets"), MODE_LIVE);
        assert_eq!(mode_for("https://api.alpaca.markets/v2"), MODE_LIVE);
    }

    #[test]
    fn anything_unrecognized_is_live_not_paper() {
        // Fail safe: an unknown deployment shows the cautious badge. Never
        // reassure the operator they are on paper when we cannot prove it.
        assert_eq!(mode_for(""), MODE_LIVE);
        assert_eq!(mode_for("not a url"), MODE_LIVE);
        assert_eq!(mode_for("https://localhost:9000"), MODE_LIVE);
    }

    #[test]
    fn a_lookalike_host_is_live() {
        assert_eq!(
            mode_for("https://paper-api.alpaca.markets.evil.com"),
            MODE_LIVE
        );
        assert_eq!(mode_for("https://notpaper-api.alpaca.markets"), MODE_LIVE);
    }

    #[test]
    fn the_paper_host_only_counts_as_the_authority() {
        // The host is what the client talks to. The same string appearing in
        // a path, query, or userinfo must not flip the badge to paper.
        assert_eq!(
            mode_for("https://evil.com/?u=https://paper-api.alpaca.markets"),
            MODE_LIVE
        );
        assert_eq!(
            mode_for("https://paper-api.alpaca.markets@evil.com"),
            MODE_LIVE
        );
    }

    #[test]
    fn userinfo_before_the_paper_host_still_reads_as_paper() {
        assert_eq!(
            mode_for("https://user@paper-api.alpaca.markets"),
            MODE_PAPER
        );
    }
}
