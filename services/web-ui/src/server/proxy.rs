//! Server-only: forward the browser's core-api session cookie to core-api.
//! web-ui stores no credentials; it relays the inbound Cookie header verbatim
//! and passes core-api's Set-Cookie back. core-api stays the auth authority.
#![cfg(feature = "server")]

use dioxus::prelude::dioxus_fullstack::FullstackContext;
use reqwest::header::{COOKIE, SET_COOKIE};

/// Build the core-api URL for a path. Pure, unit-tested.
pub fn core_url(base: &str, path: &str) -> String {
    debug_assert!(
        path.starts_with('/') && !path.contains("://"),
        "proxy path must be a rooted, scheme-less path"
    );
    format!("{}{}", base.trim_end_matches('/'), path)
}

/// Where core-api lives. Server-side config only, read from this process's
/// own environment — the browser never supplies or influences this value, so
/// there is no SSRF lever through the proxy target.
fn core_api_base() -> String {
    common::config::env_or("CORE_API_URL", "http://localhost:8080")
}

/// Read the browser's inbound `Cookie` header verbatim, if present. The
/// value is only ever handed to the outbound request builder below — never
/// passed to `tracing`/`println!`/logged in any form.
fn inbound_cookie_header() -> Option<String> {
    let ctx = FullstackContext::current()?;
    let parts = ctx.parts_mut();
    parts
        .headers
        .get(COOKIE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

/// Relay core-api's `session` Set-Cookie back to the browser, if the
/// response set one.
///
/// Deliberately relays only the `session` cookie (the one auth continuity
/// needs), not every Set-Cookie core-api sent. `FullstackContext::
/// add_response_header` (dioxus-fullstack-core 0.7.9) sets the response
/// header via `HeaderMap::insert`, which *overwrites* any prior value for
/// the same header name rather than appending — there is no public
/// append-style API in this version. core-api's login response sets two
/// cookies (`session`, `csrf_token`) under the same `Set-Cookie` header
/// name, so calling this once per upstream Set-Cookie value would silently
/// drop all but the last one.
///
/// CSRF is enforced by core-api's `require_auth` only on unsafe HTTP methods
/// (POST/PUT/PATCH/DELETE). `POST /auth/login` is exempt because it is a
/// public route (never wrapped by `require_auth`); `GET /auth/me` and
/// `GET /capabilities` are exempt because GET is a safe method. All three
/// therefore work with a session-cookie-only relay.
///
/// A mutating proxy does **not** need a second cookie relayed here — see
/// `forward_post_json_csrf` below. core-api compares the `x-csrf-token`
/// header against the *session row's* token
/// (`core-api/src/auth/session.rs:148-156`), not against the cookie — it is a
/// synchronizer token, not a double-submit cookie. So the token travels from
/// the page into the mutating server function as a body argument, and that
/// function sets the header on the outbound request. The browser never needs
/// to read the `csrf_token` cookie, and `add_response_header`'s
/// insert-not-append behavior never becomes a problem. See
/// `docs/superpowers/specs/2026-07-28-sp3-order-path-ui-design.md`
/// (decision 1 and finding C1) for why the alternative — having web-ui fetch
/// the token itself on the caller's behalf — is unsafe.
fn relay_session_cookie(upstream_headers: &reqwest::header::HeaderMap) {
    let Some(ctx) = FullstackContext::current() else {
        return;
    };
    let session_cookie = upstream_headers
        .get_all(SET_COOKIE)
        .iter()
        .find_map(|v| v.to_str().ok().filter(|s| s.starts_with("session=")));
    if let Some(raw) = session_cookie {
        if let Ok(value) = reqwest::header::HeaderValue::from_str(raw) {
            ctx.add_response_header(SET_COOKIE, value);
        }
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::new()
}

/// `GET path` on core-api, forwarding the inbound session cookie.
pub async fn forward_get(path: &str) -> Result<reqwest::Response, reqwest::Error> {
    let mut req = client().get(core_url(&core_api_base(), path));
    if let Some(cookie) = inbound_cookie_header() {
        req = req.header(COOKIE, cookie);
    }
    req.send().await
}

/// `POST path` with a JSON `body` on core-api, forwarding the inbound
/// session cookie and relaying core-api's `session` Set-Cookie (if any)
/// back to the browser. Never logs `body` — callers pass credentials here.
pub async fn forward_post_json<T>(path: &str, body: &T) -> Result<reqwest::Response, reqwest::Error>
where
    T: serde::Serialize + ?Sized,
{
    let mut req = client().post(core_url(&core_api_base(), path)).json(body);
    if let Some(cookie) = inbound_cookie_header() {
        req = req.header(COOKIE, cookie);
    }
    let resp = req.send().await?;
    relay_session_cookie(resp.headers());
    Ok(resp)
}

/// `POST path` with a JSON `body` on core-api, forwarding the inbound session
/// cookie **and** the caller's CSRF token as `x-csrf-token`.
///
/// Use this for every mutating request behind core-api's `require_auth`;
/// `forward_post_json` is for public routes only. core-api compares the
/// header against the session row's token
/// (`core-api/src/auth/session.rs:148-156`), so the token travels as a
/// server-fn body argument from the page — the browser never reads the
/// `csrf_token` cookie and no second `Set-Cookie` is ever relayed.
///
/// Never logs `body` or `csrf_token`.
#[allow(dead_code)] // First caller lands in SP3 Branch 3 (the order ticket).
pub async fn forward_post_json_csrf<T>(
    path: &str,
    body: &T,
    csrf_token: &str,
) -> Result<reqwest::Response, reqwest::Error>
where
    T: serde::Serialize + ?Sized,
{
    let mut req = client()
        .post(core_url(&core_api_base(), path))
        .json(body)
        .header("x-csrf-token", csrf_token);
    if let Some(cookie) = inbound_cookie_header() {
        req = req.header(COOKIE, cookie);
    }
    let resp = req.send().await?;
    relay_session_cookie(resp.headers());
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_url_joins_without_double_slash() {
        assert_eq!(
            core_url("http://core:8080/", "/leaderboard"),
            "http://core:8080/leaderboard"
        );
    }

    #[test]
    fn core_url_joins_when_base_has_no_trailing_slash() {
        assert_eq!(
            core_url("http://core:8080", "/auth/me"),
            "http://core:8080/auth/me"
        );
    }
}
