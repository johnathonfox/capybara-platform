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
        .map_err(|e| ServerFnError::new(format!("core-api request failed: {e}")))?;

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
        .map_err(|e| ServerFnError::new(format!("core-api request failed: {e}")))?;

    if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        return Ok(None);
    }
    if !resp.status().is_success() {
        return Err(ServerFnError::new(format!(
            "core-api returned {}",
            resp.status()
        )));
    }

    let user: UserView = resp
        .json()
        .await
        .map_err(|e| ServerFnError::new(format!("failed to parse core-api response: {e}")))?;
    Ok(Some(user))
}
