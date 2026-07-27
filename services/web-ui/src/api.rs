//! The `#[server]` functions web-ui's screens call. Each one is a thin proxy
//! to core-api: on the server they forward the browser's session cookie via
//! `server::proxy` and relay core-api's response; on the client the
//! `#[server]` macro generates the network-calling stub automatically. web-ui
//! never validates a password, mints a session, or otherwise decides auth —
//! core-api does (CLAUDE.md principle #1).

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

/// The authenticated user, as returned by core-api's `GET /auth/me`.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct UserView {
    pub username: String,
    pub role: String,
}

/// One row of core-api's `GET /leaderboard`, mirrored verbatim
/// (`services/core-api/src/leaderboard.rs::LeaderboardEntry`). A strategy
/// with no backtest yet is still listed, with `rank`/`score` and every metric
/// `None` — it must be shown, not filtered out. `entry_cash_flow` is a
/// decimal string that is realized cash flow of ATTRIBUTED (entry-only) legs
/// — NOT full realized P&L (close/bracket-child legs aren't attributed yet);
/// it renders as a display-only column, never as "profit". Every numeric
/// field here is a `String` on the wire (money is never a float, CLAUDE.md
/// principle #4) and must render verbatim, never parsed to `f64`.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct LeaderboardEntry {
    pub rank: Option<u32>,
    pub id: String,
    pub sharpe: Option<String>,
    pub total_return_pct: Option<String>,
    pub max_drawdown_pct: Option<String>,
    pub num_trades: Option<i64>,
    pub entry_cash_flow: String,
    pub score: Option<String>,
}

/// Classify a `reqwest::Error` into a safe, static summary for server-side
/// logs. Deliberately never interpolates the error's `Display` — for a
/// connect/timeout failure that can embed `CORE_API_URL` (an internal
/// host:port), which must never cross into a log line, let alone the
/// browser-facing error this classification feeds alongside.
#[cfg(feature = "server")]
fn safe_error_kind(e: &reqwest::Error) -> &'static str {
    if e.is_timeout() {
        "timeout"
    } else if e.is_connect() {
        "connect"
    } else if e.is_decode() {
        "decode"
    } else if e.is_body() {
        "body"
    } else if e.is_request() {
        "request"
    } else {
        "other"
    }
}

/// Proxy `POST /auth/login` to core-api. Never logs `username`/`password`/
/// `totp` — only the boolean success result crosses back to the browser.
#[server]
pub async fn login(
    username: String,
    password: String,
    totp: Option<String>,
) -> Result<bool, ServerFnError> {
    // The body core-api's `POST /auth/login` expects. `code` is core-api's
    // TOTP field name (`LoginReq.code` in
    // `services/core-api/src/auth/http.rs`); core-api always requires MFA,
    // so an absent `totp` is forwarded as an empty string rather than
    // omitted — core-api will then fail the request with its own `invalid
    // credentials` response, exactly as if a human typed nothing into the
    // code field. web-ui does not decide this; it forwards. Declared local
    // to this function (not module-level) so it only exists in the
    // server-only body the `#[server]` macro compiles behind
    // `cfg(feature = "server")` — never in the client's WASM bundle.
    #[derive(Serialize)]
    struct LoginBody<'a> {
        username: &'a str,
        password: &'a str,
        code: &'a str,
    }

    let code = totp.as_deref().unwrap_or("");
    let body = LoginBody {
        username: &username,
        password: &password,
        code,
    };

    let resp = crate::server::proxy::forward_post_json("/auth/login", &body)
        .await
        .map_err(|e| {
            tracing::warn!(
                path = "/auth/login",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            ServerFnError::new("could not reach core-api")
        })?;

    // Any non-2xx (bad credentials, missing/incorrect TOTP, rate limited,
    // MFA not enrolled) is reported as "did not succeed", not an error --
    // the caller doesn't get to distinguish *why* login failed, matching
    // core-api's own anti-enumeration posture.
    Ok(resp.status().is_success())
}

/// Proxy `GET /auth/me` to core-api using the forwarded session cookie.
/// `Ok(None)` on 401 (unauthenticated); `Ok(Some(user))` on success.
#[server]
pub async fn current_user() -> Result<Option<UserView>, ServerFnError> {
    let resp = crate::server::proxy::forward_get("/auth/me")
        .await
        .map_err(|e| {
            tracing::warn!(
                path = "/auth/me",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            ServerFnError::new("could not reach core-api")
        })?;

    if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        return Ok(None);
    }
    if !resp.status().is_success() {
        return Err(ServerFnError::new(format!(
            "core-api returned {}",
            resp.status()
        )));
    }

    let user: UserView = resp.json().await.map_err(|e| {
        tracing::warn!(
            path = "/auth/me",
            kind = safe_error_kind(&e),
            "failed to parse core-api response"
        );
        ServerFnError::new("could not reach core-api")
    })?;
    Ok(Some(user))
}

/// Proxy `GET /leaderboard` to core-api using the forwarded session cookie.
/// Auth-required on core-api's side; `RequireAuth` (the guarded route this
/// is mounted behind) already ensures a session exists before this runs, but
/// a 401 here (e.g. a session that expired between the guard's check and
/// this call) is still surfaced as an error rather than an empty list, so
/// the screen can show it instead of silently rendering nothing.
#[server]
pub async fn leaderboard() -> Result<Vec<LeaderboardEntry>, ServerFnError> {
    let resp = crate::server::proxy::forward_get("/leaderboard")
        .await
        .map_err(|e| {
            tracing::warn!(
                path = "/leaderboard",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            ServerFnError::new("could not reach core-api")
        })?;

    if !resp.status().is_success() {
        return Err(ServerFnError::new(format!(
            "core-api returned {}",
            resp.status()
        )));
    }

    let entries: Vec<LeaderboardEntry> = resp.json().await.map_err(|e| {
        tracing::warn!(
            path = "/leaderboard",
            kind = safe_error_kind(&e),
            "failed to parse core-api response"
        );
        ServerFnError::new("could not reach core-api")
    })?;
    Ok(entries)
}
