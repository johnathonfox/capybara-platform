//! `GET /capabilities` — what this deployment can actually do.
//!
//! Exists because `SUBMIT_ENABLED=false` unmounts the entire submission arm
//! (`main.rs`), so `GET /orders`, `GET /positions`, `GET /account/equity`,
//! `GET /account/summary` and
//! every `/admin/*` route return 404 — indistinguishable, from a client, from
//! a broken deployment. This route is mounted independently of the submission
//! arm so a client can tell "disarmed on purpose" from "something is wrong",
//! and can show the operator which broker the service is pointed at
//! (CLAUDE.md #7: paper is the default; live is a values-file promotion,
//! never a code branch). It still lives on the protected surface, so it is
//! unavailable when auth is enabled and the database is down.
//!
//! Reports no hostnames, URLs, credentials, or counts — only facts a
//! logged-in operator is entitled to: arming, mode, the MFA bypass, and which
//! risk dependencies failed to connect at boot (gap #24's sibling, #47).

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
    let authority = after_scheme
        .split(['/', '\\', '?', '#'])
        .next()
        .unwrap_or("");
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
    /// Reported so an operator can SEE that the TOTP factor is being skipped.
    /// A bypass nobody can observe is one that gets left on.
    pub mfa_bypass: bool,
    /// Risk dependencies that failed to connect at boot, as stable codes in a
    /// fixed order ([`risk_degraded`]). Fixed for the life of the process:
    /// each is connected once and nothing reconnects it, so a missing one
    /// stays missing until core-api restarts.
    pub risk_degraded: Vec<&'static str>,
}

/// The gateway's streaming quote cache (Redis) is not connected: risk quotes
/// use Alpaca's REST quote only, and an unpriced order cannot be sized for the
/// overnight-gap check.
pub const RISK_DEP_QUOTE_CACHE: &str = "quote_cache";
/// The marketdata database holding `instrument_gap_stats` is not connected:
/// the overnight-gap check answers Unknown, which ALLOWS every order.
pub const RISK_DEP_GAP_STATS: &str = "gap_stats";

/// Which risk dependencies are missing, in a fixed order.
///
/// `None` means "not built in this configuration" (no submission arm, so no
/// marketdata pool was ever asked for) and is never reported: a dependency
/// nothing reads is not a degraded one. Only a definite `Some(false)` — tried
/// and failed — is.
pub fn risk_degraded(
    quote_cache_connected: Option<bool>,
    gap_stats_connected: Option<bool>,
) -> Vec<&'static str> {
    let mut out = Vec::new();
    if quote_cache_connected == Some(false) {
        out.push(RISK_DEP_QUOTE_CACHE);
    }
    if gap_stats_connected == Some(false) {
        out.push(RISK_DEP_GAP_STATS);
    }
    out
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Capabilities {
    pub submit_enabled: bool,
    pub admin_available: bool,
    pub mode: &'static str,
    #[serde(default)]
    pub mfa_bypass: bool,
    /// Always present; `[]` when every risk dependency connected.
    pub risk_degraded: Vec<&'static str>,
}

pub fn router(state: CapabilitiesState) -> Router {
    Router::new()
        .route("/capabilities", get(capabilities))
        .with_state(state)
}

/// Admin controls are available only when the routes are mounted AND the
/// caller is a known admin. No user means no admin: `require_admin` fails
/// closed, so those routes 403 even where they exist.
pub fn admin_available(submit_enabled: bool, role: Option<&str>) -> bool {
    submit_enabled && role == Some("admin")
}

/// `AuthedUser` is optional because this router is merged into the protected
/// surface, which is only wrapped by `require_auth` when `AUTH_ENABLED` is
/// on. With no user present we report `admin_available: false` — and that is
/// accurate, not merely cautious: `require_admin` is layered inside
/// `admin::router` and fails closed without an `AuthedUser`, so with auth
/// disabled every `/admin/*` route returns 403 even though it is mounted.
/// Availability, not mere existence, is what a client can act on.
async fn capabilities(
    State(st): State<CapabilitiesState>,
    user: Option<Extension<AuthedUser>>,
) -> impl IntoResponse {
    let role = user.as_ref().map(|Extension(u)| u.role.as_str());
    Json(Capabilities {
        submit_enabled: st.submit_enabled,
        admin_available: admin_available(st.submit_enabled, role),
        mode: st.mode,
        mfa_bypass: st.mfa_bypass,
        risk_degraded: st.risk_degraded.clone(),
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

    #[test]
    fn a_backslash_terminates_the_authority_like_the_url_parser_does() {
        // The WHATWG parser (url-2.5.8/src/parser.rs:899) breaks the authority
        // at `\` for special schemes, before `@` is considered — so the real
        // request goes to evil.com. Returning `paper` here would be the exact
        // failure this function exists to prevent.
        assert_eq!(
            mode_for("https://evil.com\\@paper-api.alpaca.markets"),
            MODE_LIVE
        );
        assert_eq!(
            mode_for("https://evil.com\\paper-api.alpaca.markets"),
            MODE_LIVE
        );
    }

    #[test]
    fn admin_available_requires_both_submission_and_admin_role() {
        assert!(admin_available(true, Some("admin")));
        assert!(!admin_available(true, Some("trader")));
        assert!(!admin_available(false, Some("admin")));
        assert!(!admin_available(false, Some("trader")));
    }

    #[test]
    fn admin_available_fails_safe_with_no_user() {
        // The gap Important-2 exploited: no `AuthedUser` extension (e.g.
        // AUTH_ENABLED=false) must never report admin controls as available,
        // even when submission is armed.
        assert!(!admin_available(true, None));
        assert!(!admin_available(false, None));
    }

    #[test]
    fn risk_degraded_names_only_what_was_tried_and_failed() {
        assert!(risk_degraded(Some(true), Some(true)).is_empty());
        assert_eq!(
            risk_degraded(Some(false), Some(true)),
            [RISK_DEP_QUOTE_CACHE]
        );
        assert_eq!(risk_degraded(Some(true), Some(false)), [RISK_DEP_GAP_STATS]);
        // Fixed order, so a client can diff two reads without sorting.
        assert_eq!(
            risk_degraded(Some(false), Some(false)),
            [RISK_DEP_QUOTE_CACHE, RISK_DEP_GAP_STATS]
        );
    }

    /// No submission arm means no marketdata pool was ever asked for. A
    /// dependency nothing reads is not degraded, and saying so would put a
    /// standing red banner on every disarmed deployment.
    #[test]
    fn a_dependency_not_built_is_not_degraded() {
        assert!(risk_degraded(Some(true), None).is_empty());
        assert!(risk_degraded(None, None).is_empty());
        assert_eq!(risk_degraded(Some(false), None), [RISK_DEP_QUOTE_CACHE]);
    }

    #[tokio::test]
    async fn the_route_reports_risk_degraded_and_an_empty_list_is_present() {
        use axum::{body::Body, http::Request};
        use tower::ServiceExt;

        async fn read(risk_degraded: Vec<&'static str>) -> serde_json::Value {
            let app = router(CapabilitiesState {
                submit_enabled: true,
                mode: MODE_PAPER,
                mfa_bypass: false,
                risk_degraded,
            });
            let req = Request::builder()
                .uri("/capabilities")
                .body(Body::empty())
                .unwrap();
            let resp = app.oneshot(req).await.unwrap();
            assert_eq!(resp.status(), axum::http::StatusCode::OK);
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            serde_json::from_slice(&bytes).unwrap()
        }

        let json = read(vec![RISK_DEP_GAP_STATS]).await;
        assert_eq!(json["risk_degraded"], serde_json::json!(["gap_stats"]));
        // Healthy is `[]`, present: an absent field would read as "this
        // core-api predates the check", not "nothing is degraded".
        let json = read(vec![]).await;
        assert_eq!(json["risk_degraded"], serde_json::json!([]));
    }
}
