//! The protected-router guard: resolve the opaque session cookie (401 if
//! absent/expired), enforce CSRF on unsafe methods (403, webhook prefixes
//! exempt), and inject `AuthedUser`. Plus scheme-aware Set-Cookie builders.

use std::sync::Arc;

use axum::{
    extract::{Request, State},
    http::{header, HeaderMap, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use cookie::{Cookie, SameSite};
use serde_json::json;

use crate::auth::{csrf, db, token};

pub const SESSION_COOKIE: &str = "session";
pub const CSRF_COOKIE: &str = "csrf_token";
pub const CSRF_HEADER: &str = "x-csrf-token";

/// The synthetic role minted for a valid `BOT_SERVICE_TOKEN` bearer. Not a
/// row in the users table — no human ever holds it. Named here rather than
/// spelled inline so the gates that *accept* it and the branch below that
/// *mints* it cannot drift apart silently.
pub const ROLE_SERVICE: &str = "service";
/// The role `auth::http`'s setup flow gives the first user.
pub const ROLE_ADMIN: &str = "admin";

#[derive(Clone)]
pub struct AuthedUser {
    pub username: String,
    pub role: String,
    pub csrf_token: String,
}

/// State the `require_auth` middleware needs.
#[derive(Clone)]
pub struct AuthMwState {
    pub pool: sqlx::PgPool,
    pub csrf_exempt_prefixes: Arc<Vec<String>>,
    /// The bot-runtime service bearer secret (`BOT_SERVICE_TOKEN`). `None`
    /// when unset — disables the whole service-token path, so no alternate
    /// auth surface exists unless an operator deliberately configures it.
    pub bot_service_token: Arc<Option<String>>,
}

/// Read a named cookie value from the request headers.
pub fn read_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    Cookie::split_parse(raw.to_string())
        .filter_map(Result::ok)
        .find(|c| c.name() == name)
        .map(|c| c.value().to_string())
}

fn build_cookie(
    name: &str,
    value: &str,
    http_only: bool,
    secure: bool,
    max_age_secs: i64,
) -> String {
    Cookie::build((name.to_string(), value.to_string()))
        .path("/")
        .http_only(http_only)
        .secure(secure)
        .same_site(SameSite::Strict)
        .max_age(cookie::time::Duration::seconds(max_age_secs))
        .build()
        .to_string()
}

pub fn session_cookie(value: &str, secure: bool, max_age_secs: i64) -> String {
    build_cookie(SESSION_COOKIE, value, true, secure, max_age_secs)
}
pub fn csrf_cookie(value: &str, secure: bool, max_age_secs: i64) -> String {
    build_cookie(CSRF_COOKIE, value, false, secure, max_age_secs)
}
pub fn clear_cookie(name: &str, secure: bool) -> String {
    build_cookie(name, "", name == SESSION_COOKIE, secure, 0)
}

fn is_unsafe(m: &Method) -> bool {
    matches!(
        *m,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}

fn deny(code: StatusCode, err: &str) -> Response {
    (code, Json(json!({ "error": err }))).into_response()
}

/// Extract a bearer token's value from the `Authorization` header, if present
/// and well-formed (`Bearer <token>`).
fn bearer_token(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    raw.strip_prefix("Bearer ").map(str::to_string)
}

/// Session guard + CSRF check + `AuthedUser` injection.
pub async fn require_auth(State(st): State<AuthMwState>, mut req: Request, next: Next) -> Response {
    // Exempt (webhook) prefixes bypass the guard entirely: a server-to-server
    // webhook carries no session cookie and no CSRF token, so neither the
    // session gate nor the double-submit check can pass (LESSONS §7). Such a
    // handler authenticates itself (e.g. signature verification). The prefix
    // list is operator-configured and empty by default, so no route is public
    // unless deliberately listed.
    if csrf::is_csrf_exempt(req.uri().path(), &st.csrf_exempt_prefixes) {
        return next.run(req).await;
    }

    // Service-token path (additive, bot-runtime): a configured
    // BOT_SERVICE_TOKEN lets a headless bot present
    // `Authorization: Bearer <token>` instead of a session cookie. A
    // *presented* token is checked by constant-time compare and either
    // grants access as a synthetic service caller (bypassing CSRF — there is
    // no cookie to double-submit against on a server-to-server call) or
    // hard-fails 401. An *absent* header falls through to the human
    // session+CSRF flow below, unchanged. No configured secret means this
    // branch never runs — today's behavior is untouched.
    if let Some(expected) = st.bot_service_token.as_ref() {
        let headers = req.headers().clone();
        if let Some(supplied) = bearer_token(&headers) {
            return if common::ct::ct_eq(supplied.as_bytes(), expected.as_bytes()) {
                req.extensions_mut().insert(AuthedUser {
                    username: "bot-runtime".to_string(),
                    role: ROLE_SERVICE.to_string(),
                    csrf_token: String::new(),
                });
                next.run(req).await
            } else {
                deny(StatusCode::UNAUTHORIZED, "unauthenticated")
            };
        }
    }

    let now_ns = common::time::now_unix_ns();
    let headers = req.headers().clone();

    let Some(raw) = read_cookie(&headers, SESSION_COOKIE) else {
        return deny(StatusCode::UNAUTHORIZED, "unauthenticated");
    };
    let sess = match db::get_session(&st.pool, &token::hash_token(&raw), now_ns).await {
        Ok(Some(s)) => s,
        Ok(None) => return deny(StatusCode::UNAUTHORIZED, "unauthenticated"),
        Err(e) => {
            tracing::error!(error = %e, "session lookup failed");
            return deny(StatusCode::INTERNAL_SERVER_ERROR, "internal");
        }
    };

    // Exempt paths already returned above, so every request here is guarded.
    if is_unsafe(req.method()) {
        let supplied = headers
            .get(CSRF_HEADER)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !common::ct::ct_eq(supplied.as_bytes(), sess.csrf_token.as_bytes()) {
            return deny(StatusCode::FORBIDDEN, "csrf");
        }
    }

    req.extensions_mut().insert(AuthedUser {
        username: sess.username,
        role: sess.role,
        csrf_token: sess.csrf_token,
    });
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{header, HeaderMap};

    #[test]
    fn session_cookie_is_httponly_strict_secure() {
        let c = session_cookie("abc", true, 3600);
        assert!(c.contains("session=abc"));
        assert!(c.contains("HttpOnly"));
        assert!(c.contains("SameSite=Strict"));
        assert!(c.contains("Secure"));
        assert!(c.contains("Path=/"));
    }
    #[test]
    fn csrf_cookie_is_readable_by_js() {
        let c = csrf_cookie("t", true, 3600);
        assert!(c.contains("csrf_token=t"));
        assert!(!c.contains("HttpOnly"));
        assert!(c.contains("SameSite=Strict"));
    }
    #[test]
    fn insecure_when_flag_false() {
        assert!(!session_cookie("abc", false, 3600).contains("Secure"));
    }
    #[test]
    fn read_cookie_finds_named_value() {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, "a=1; session=xyz; b=2".parse().unwrap());
        assert_eq!(read_cookie(&h, "session").as_deref(), Some("xyz"));
        assert_eq!(read_cookie(&h, "missing"), None);
    }

    #[test]
    fn bearer_token_extracts_the_value_after_the_bearer_prefix() {
        let mut h = HeaderMap::new();
        h.insert(header::AUTHORIZATION, "Bearer abc123".parse().unwrap());
        assert_eq!(bearer_token(&h).as_deref(), Some("abc123"));
    }
    #[test]
    fn bearer_token_is_none_without_the_header() {
        assert_eq!(bearer_token(&HeaderMap::new()), None);
    }
    #[test]
    fn bearer_token_is_none_for_a_non_bearer_scheme() {
        let mut h = HeaderMap::new();
        h.insert(header::AUTHORIZATION, "Basic abc123".parse().unwrap());
        assert_eq!(bearer_token(&h), None);
    }
}
