//! The auth HTTP surface. Public routes (setup/confirm/login) establish the
//! session and are rate-limited in-handler by username; protected routes
//! (logout/me/csrf) sit behind `require_auth`. `build_router` composes the two
//! and is shared by main.rs and the integration test so wiring is identical.

use std::sync::{Arc, Mutex};

use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::auth::{
    db, password,
    ratelimit::{Decision, RateLimiter},
    session::{self, AuthMwState, AuthedUser},
    token, totp,
};

#[derive(Clone)]
pub struct AuthState {
    pub pool: sqlx::PgPool,
    pub limiter: Arc<Mutex<RateLimiter>>,
    pub cookie_secure: bool,
    pub session_ttl_ns: i64,
    /// A "Keep me signed in" session's length; `None` when the option is off
    /// (`config::resolve_remember_ttl`).
    pub remember_ttl_ns: Option<i64>,
    /// The RESOLVED dev bypass — `config::resolve_mfa_bypass`, never the raw
    /// env var, so a live deployment cannot carry it in.
    pub mfa_bypass: bool,
}

#[derive(Deserialize)]
pub struct SetupReq {
    pub username: String,
    pub password: String,
}
#[derive(Serialize)]
pub struct SetupResp {
    pub otpauth_url: String,
    pub secret_base32: String,
}
#[derive(Deserialize)]
pub struct ConfirmReq {
    pub username: String,
    pub password: String,
    pub code: String,
}
#[derive(Deserialize)]
pub struct LoginReq {
    pub username: String,
    pub password: String,
    pub code: String,
    /// "Keep me signed in": the session lasts `remember_ttl_ns` instead of
    /// `session_ttl_ns`. Absent means false, so older callers are unchanged.
    #[serde(default)]
    pub remember: bool,
}
#[derive(Serialize)]
pub struct LoginResp {
    pub username: String,
    pub role: String,
    pub csrf_token: String,
}

pub fn public_router(state: AuthState) -> Router {
    Router::new()
        .route("/auth/setup", post(setup))
        .route("/auth/setup-status", get(setup_status))
        .route("/auth/login-options", get(login_options))
        .route("/auth/mfa/confirm", post(confirm))
        .route("/auth/login", post(login))
        .with_state(state)
}

pub fn protected_router(state: AuthState) -> Router {
    Router::new()
        .route("/auth/logout", post(logout))
        .route("/auth/me", get(me))
        .route("/auth/csrf", get(csrf_ep))
        .with_state(state)
}

/// Compose public + (protected + `protected_extra`) with the auth layer. Shared
/// by main.rs (passing the D submit router as `protected_extra`) and tests.
pub fn build_router(
    auth_state: AuthState,
    mw_state: AuthMwState,
    protected_extra: Router,
) -> Router {
    let protected = protected_router(auth_state.clone())
        .merge(protected_extra)
        .layer(axum::middleware::from_fn_with_state(
            mw_state,
            session::require_auth,
        ));
    public_router(auth_state).merge(protected)
}

fn now_ns() -> i64 {
    common::time::now_unix_ns()
}

/// How long a new session lasts. "Keep me signed in" gets the remember length
/// when that option is on, and the ordinary length otherwise.
pub fn session_ttl_ns(remember: bool, ordinary_ns: i64, remember_ns: Option<i64>) -> i64 {
    match (remember, remember_ns) {
        (true, Some(ns)) => ns,
        _ => ordinary_ns,
    }
}

fn rate_ok(st: &AuthState, key: &str) -> bool {
    let mut l = st.limiter.lock().expect("rate limiter poisoned");
    matches!(l.check(key, now_ns()), Decision::Allowed)
}

fn json_err(code: StatusCode, msg: &str) -> Response {
    (code, Json(json!({ "error": msg }))).into_response()
}
fn too_many() -> Response {
    json_err(StatusCode::TOO_MANY_REQUESTS, "rate limited")
}
fn unauthorized() -> Response {
    json_err(StatusCode::UNAUTHORIZED, "invalid credentials")
}
fn internal() -> Response {
    json_err(StatusCode::INTERNAL_SERVER_ERROR, "internal")
}

/// Public, read-only: whether this deployment still needs its first operator.
/// Drives web-ui's first-run wizard. Reveals only "zero accounts or not" --
/// which `POST /auth/setup` (201 vs 409) already discloses to anyone who asks
/// -- never a username, a count above zero, or MFA state.
async fn setup_status(State(st): State<AuthState>) -> Response {
    match db::user_count(&st.pool).await {
        Ok(n) => Json(json!({ "setup_required": n == 0 })).into_response(),
        Err(_) => internal(),
    }
}

/// Public, read-only: what the sign-in form may offer. `remember_secs` is how
/// long "Keep me signed in" keeps a session, or null when the option is off,
/// so the form labels the box with the real length or leaves it out. A
/// configured duration is all it reveals.
async fn login_options(State(st): State<AuthState>) -> Response {
    Json(json!({ "remember_secs": st.remember_ttl_ns.map(|ns| ns / 1_000_000_000) }))
        .into_response()
}

async fn setup(State(st): State<AuthState>, Json(req): Json<SetupReq>) -> Response {
    if !rate_ok(&st, &req.username) {
        return too_many();
    }
    let Ok(pw_hash) = password::hash(&req.password) else {
        return internal();
    };
    let Ok((secret, url)) = totp::enroll(&req.username) else {
        return internal();
    };
    match db::create_admin_if_first(
        &st.pool,
        &req.username,
        &pw_hash,
        &secret,
        "admin",
        now_ns(),
    )
    .await
    {
        Ok(true) => (
            StatusCode::CREATED,
            Json(SetupResp {
                otpauth_url: url,
                secret_base32: secret,
            }),
        )
            .into_response(),
        Ok(false) => json_err(StatusCode::CONFLICT, "already initialized"),
        Err(e) => {
            tracing::error!(error = %e, "create_admin_if_first");
            internal()
        }
    }
}

async fn confirm(State(st): State<AuthState>, Json(req): Json<ConfirmReq>) -> Response {
    if !rate_ok(&st, &req.username) {
        return too_many();
    }
    let user = match db::get_user(&st.pool, &req.username).await {
        Ok(Some(u)) => u,
        Ok(None) => return unauthorized(),
        Err(e) => {
            tracing::error!(error = %e, "get_user");
            return internal();
        }
    };
    if !password::verify(&req.password, &user.password_hash) {
        return unauthorized();
    }
    let secs = (now_ns() / 1_000_000_000) as u64;
    if !matches!(totp::verify(&user.totp_secret, &req.code, secs), Ok(true)) {
        return unauthorized();
    }
    if let Err(e) = db::activate_mfa(&st.pool, &req.username).await {
        tracing::error!(error = %e, "activate_mfa");
        return internal();
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn login(State(st): State<AuthState>, Json(req): Json<LoginReq>) -> Response {
    if !rate_ok(&st, &req.username) {
        return too_many();
    }
    let user = match db::get_user(&st.pool, &req.username).await {
        Ok(Some(u)) => u,
        Ok(None) => {
            // Equalize timing for unknown usernames (anti-enumeration).
            let _ = password::verify(&req.password, password::dummy_hash());
            return unauthorized();
        }
        Err(e) => {
            tracing::error!(error = %e, "get_user");
            return internal();
        }
    };
    if !password::verify(&req.password, &user.password_hash) {
        return unauthorized();
    }
    // The dev bypass skips the SECOND factor and nothing else: the password
    // check above still ran, and a wrong password is still rejected. It also
    // waives the enrollment gate, because a bypass that still demanded
    // enrollment would send a fresh dev database back to the runbook and be
    // half a feature.
    //
    // Warned on EVERY login, not once at startup. A single boot line scrolls
    // away, and the failure this guards against is the flag being left on and
    // forgotten — which is precisely when nobody is reading boot logs.
    if st.mfa_bypass {
        tracing::warn!(
            username = %req.username,
            "AUTH_DEV_BYPASS_MFA is active: TOTP was NOT verified for this login"
        );
    } else {
        if !user.mfa_enabled {
            return json_err(StatusCode::FORBIDDEN, "mfa enrollment incomplete");
        }
        let secs = (now_ns() / 1_000_000_000) as u64;
        if !matches!(totp::verify(&user.totp_secret, &req.code, secs), Ok(true)) {
            return unauthorized();
        }
    }

    let raw = token::new_opaque_token();
    let csrf = token::new_csrf_token();
    let created = now_ns();
    let ttl_ns = session_ttl_ns(req.remember, st.session_ttl_ns, st.remember_ttl_ns);
    let expires = created + ttl_ns;
    if let Err(e) = db::create_session(
        &st.pool,
        &token::hash_token(&raw),
        &user.username,
        &csrf,
        created,
        expires,
    )
    .await
    {
        tracing::error!(error = %e, "create_session");
        return internal();
    }

    // The cookie lives as long as the session row, so a remembered sign-in
    // survives closing the browser and an ordinary one keeps today's length.
    let ttl_secs = ttl_ns / 1_000_000_000;
    let mut resp = (
        StatusCode::OK,
        Json(LoginResp {
            username: user.username.clone(),
            role: user.role.clone(),
            csrf_token: csrf.clone(),
        }),
    )
        .into_response();
    let h = resp.headers_mut();
    h.append(
        header::SET_COOKIE,
        session::session_cookie(&raw, st.cookie_secure, ttl_secs)
            .parse()
            .unwrap(),
    );
    h.append(
        header::SET_COOKIE,
        session::csrf_cookie(&csrf, st.cookie_secure, ttl_secs)
            .parse()
            .unwrap(),
    );
    resp
}

async fn logout(State(st): State<AuthState>, headers: HeaderMap) -> Response {
    if let Some(raw) = session::read_cookie(&headers, session::SESSION_COOKIE) {
        if let Err(e) = db::delete_session(&st.pool, &token::hash_token(&raw)).await {
            tracing::warn!(error = %e, "logout: session delete failed");
        }
    }
    let mut resp = StatusCode::NO_CONTENT.into_response();
    let h = resp.headers_mut();
    h.append(
        header::SET_COOKIE,
        session::clear_cookie(session::SESSION_COOKIE, st.cookie_secure)
            .parse()
            .unwrap(),
    );
    h.append(
        header::SET_COOKIE,
        session::clear_cookie(session::CSRF_COOKIE, st.cookie_secure)
            .parse()
            .unwrap(),
    );
    resp
}

async fn me(Extension(user): Extension<AuthedUser>) -> Response {
    Json(json!({ "username": user.username, "role": user.role })).into_response()
}

async fn csrf_ep(Extension(user): Extension<AuthedUser>) -> Response {
    Json(json!({ "csrf_token": user.csrf_token })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_req_deserializes() {
        let r: LoginReq =
            serde_json::from_str(r#"{"username":"a","password":"b","code":"123456"}"#).unwrap();
        assert_eq!(r.username, "a");
        assert_eq!(r.code, "123456");
        assert!(!r.remember, "a login without the field is not remembered");
        let r: LoginReq = serde_json::from_str(
            r#"{"username":"a","password":"b","code":"123456","remember":true}"#,
        )
        .unwrap();
        assert!(r.remember);
    }

    const HOUR_NS: i64 = 3_600 * 1_000_000_000;
    const MONTH_NS: i64 = 30 * 24 * HOUR_NS;

    #[test]
    fn a_remembered_sign_in_gets_the_remember_length() {
        assert_eq!(session_ttl_ns(true, 12 * HOUR_NS, Some(MONTH_NS)), MONTH_NS);
    }

    #[test]
    fn an_ordinary_sign_in_keeps_the_ordinary_length() {
        assert_eq!(
            session_ttl_ns(false, 12 * HOUR_NS, Some(MONTH_NS)),
            12 * HOUR_NS
        );
    }

    #[test]
    fn asking_to_be_remembered_when_the_option_is_off_gets_the_ordinary_length() {
        assert_eq!(session_ttl_ns(true, 12 * HOUR_NS, None), 12 * HOUR_NS);
    }
    #[test]
    fn setup_resp_serializes() {
        let s = SetupResp {
            otpauth_url: "otpauth://x".into(),
            secret_base32: "ABC".into(),
        };
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["otpauth_url"], "otpauth://x");
        assert_eq!(v["secret_base32"], "ABC");
    }
}
