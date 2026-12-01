//! Postgres-gated auth HTTP integration via tower oneshot. Run with a
//! throwaway postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test auth_http_it -- --ignored`.

use std::sync::{Arc, Mutex};

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
    routing::post,
    Router,
};
use core_api::auth::http::{build_router, AuthState};
use core_api::auth::ratelimit::RateLimiter;
use core_api::auth::session::AuthMwState;
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

const WIN: i64 = 60_000_000_000;
/// 30 days, as the overlays default it.
const REMEMBER_NS: i64 = 2_592_000 * 1_000_000_000;

/// Shared Postgres + per-test TRUNCATE ⇒ these tests must not run concurrently.
/// Serialize regardless of `--test-threads`; tokio's Mutex does not poison.
static DB_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    sqlx::query("TRUNCATE users, sessions")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

/// App with a stub protected `/orders` (echoes 200) and a CSRF-exempt
/// `/hooks/ping`, so the guard is exercised without the full D submit stack.
fn app(pool: sqlx::PgPool, rate_max: u32) -> Router {
    app_remembering(pool, rate_max, Some(REMEMBER_NS))
}

/// `app` with "Keep me signed in" set to `remember_ttl_ns` (`None`: off).
fn app_remembering(pool: sqlx::PgPool, rate_max: u32, remember_ttl_ns: Option<i64>) -> Router {
    let auth_state = AuthState {
        pool: pool.clone(),
        limiter: Arc::new(Mutex::new(RateLimiter::new(rate_max, WIN))),
        cookie_secure: false,
        session_ttl_ns: 3_600 * 1_000_000_000,
        remember_ttl_ns,
        mfa_bypass: false,
    };
    let mw_state = AuthMwState {
        pool,
        csrf_exempt_prefixes: Arc::new(vec!["/hooks/".to_string()]),
        bot_service_token: Arc::new(None),
        read_service_token: Arc::new(None),
    };
    let protected_extra = Router::new()
        .route("/orders", post(|| async { StatusCode::OK }))
        .route("/hooks/ping", post(|| async { StatusCode::OK }));
    build_router(auth_state, mw_state, protected_extra)
}

async fn post_json(app: &Router, uri: &str, v: serde_json::Value) -> axum::response::Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&v).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn send(app: &Router, req: Request<Body>) -> axum::response::Response {
    app.clone().oneshot(req).await.unwrap()
}

fn current_code(secret: &str) -> String {
    use totp_rs::{Algorithm, Secret, TOTP};
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let t = TOTP::new(
        Algorithm::SHA1,
        6,
        1,
        30,
        Secret::Encoded(secret.to_string()).to_bytes().unwrap(),
        Some("capybara-platform".to_string()),
        "user".to_string(),
    )
    .unwrap();
    t.generate(secs)
}

#[tokio::test]
#[ignore]
async fn full_flow_and_guards() {
    let _serial = DB_SERIAL.lock().await;
    let pool = pool().await;
    let app = app(pool.clone(), 100);

    // no account yet: setup-status says so, without auth
    let status_of = |app: Router| async move {
        let resp = send(
            &app,
            Request::builder()
                .uri("/auth/setup-status")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["setup_required"]
            .as_bool()
            .unwrap()
    };
    assert!(status_of(app.clone()).await);

    // setup → 201 + secret
    let resp = post_json(
        &app,
        "/auth/setup",
        serde_json::json!({"username":"admin","password":"pw"}),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let secret = body["secret_base32"].as_str().unwrap().to_string();

    // one account exists (even unconfirmed): setup is no longer offered
    assert!(!status_of(app.clone()).await);

    // second setup → 409
    let resp = post_json(
        &app,
        "/auth/setup",
        serde_json::json!({"username":"admin","password":"pw"}),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);

    // login before confirm → 403 (mfa incomplete)
    let resp = post_json(
        &app,
        "/auth/login",
        serde_json::json!({"username":"admin","password":"pw","code":current_code(&secret)}),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // confirm → 204
    let resp = post_json(
        &app,
        "/auth/mfa/confirm",
        serde_json::json!({"username":"admin","password":"pw","code":current_code(&secret)}),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    // login → 200 + Set-Cookie
    let resp = post_json(
        &app,
        "/auth/login",
        serde_json::json!({"username":"admin","password":"pw","code":current_code(&secret)}),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let session_pair = resp
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().to_string())
        .find(|c| c.starts_with("session="))
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let csrf = body["csrf_token"].as_str().unwrap().to_string();

    // unauthenticated order POST → 401
    let resp = send(
        &app,
        Request::builder()
            .method("POST")
            .uri("/orders")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // authenticated order POST WITHOUT csrf → 403
    let resp = send(
        &app,
        Request::builder()
            .method("POST")
            .uri("/orders")
            .header(header::COOKIE, &session_pair)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // authenticated order POST WITH csrf → 200
    let resp = send(
        &app,
        Request::builder()
            .method("POST")
            .uri("/orders")
            .header(header::COOKIE, &session_pair)
            .header("x-csrf-token", &csrf)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    // COOKIELESS, CSRF-less POST to an exempt (webhook) path → 200, not 401/403
    // (LESSONS §7): a server-to-server webhook carries no session cookie and no
    // CSRF token, and must still reach its handler.
    let resp = send(
        &app,
        Request::builder()
            .method("POST")
            .uri("/hooks/ping")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    // me → 200
    let resp = send(
        &app,
        Request::builder()
            .method("GET")
            .uri("/auth/me")
            .header(header::COOKIE, &session_pair)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    // logout → 204; session now invalid → me 401
    let resp = send(
        &app,
        Request::builder()
            .method("POST")
            .uri("/auth/logout")
            .header(header::COOKIE, &session_pair)
            .header("x-csrf-token", &csrf)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let resp = send(
        &app,
        Request::builder()
            .method("GET")
            .uri("/auth/me")
            .header(header::COOKIE, &session_pair)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
#[ignore]
async fn login_rate_limited_after_max() {
    let _serial = DB_SERIAL.lock().await;
    let pool = pool().await;
    // No user created; every login is a credential failure, but the limiter
    // trips first once max is exceeded.
    let app = app(pool, 3);
    for _ in 0..3 {
        let resp = post_json(
            &app,
            "/auth/login",
            serde_json::json!({"username":"admin","password":"x","code":"000000"}),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }
    let resp = post_json(
        &app,
        "/auth/login",
        serde_json::json!({"username":"admin","password":"x","code":"000000"}),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
}

/// Set up and enrol `admin`/`pw`, returning the TOTP secret.
async fn enrolled_admin(app: &Router) -> String {
    let resp = post_json(
        app,
        "/auth/setup",
        serde_json::json!({"username":"admin","password":"pw"}),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let secret = body["secret_base32"].as_str().unwrap().to_string();
    let resp = post_json(
        app,
        "/auth/mfa/confirm",
        serde_json::json!({"username":"admin","password":"pw","code":current_code(&secret)}),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    secret
}

/// One sign-in: the `session` cookie's Max-Age in seconds, the stored
/// session's length in ns, and the cookie pair to send back.
async fn sign_in(
    app: &Router,
    pool: &sqlx::PgPool,
    secret: &str,
    remember: Option<bool>,
) -> (i64, i64, String) {
    let mut body =
        serde_json::json!({"username":"admin","password":"pw","code":current_code(secret)});
    if let Some(r) = remember {
        body["remember"] = serde_json::json!(r);
    }
    let resp = post_json(app, "/auth/login", body).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let cookie = resp
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().to_string())
        .find(|c| c.starts_with("session="))
        .unwrap();
    let max_age: i64 = cookie
        .split(';')
        .map(str::trim)
        .find_map(|p| p.strip_prefix("Max-Age="))
        .expect("the session cookie carries a Max-Age")
        .parse()
        .unwrap();
    let pair = cookie.split(';').next().unwrap().to_string();
    let stored: i64 = sqlx::query_scalar(
        "SELECT expires_at - created_at FROM sessions ORDER BY created_at DESC LIMIT 1",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    (max_age, stored, pair)
}

async fn remember_secs(app: &Router) -> serde_json::Value {
    let resp = send(
        app,
        Request::builder()
            .uri("/auth/login-options")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "public, no session needed");
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["remember_secs"].clone()
}

/// "Keep me signed in": a remembered sign-in lasts the remember length, in the
/// cookie and in the stored session alike, and still authenticates; an
/// ordinary one keeps the ordinary length.
#[tokio::test]
#[ignore]
async fn a_remembered_sign_in_lasts_thirty_days_and_an_ordinary_one_does_not() {
    let _serial = DB_SERIAL.lock().await;
    let pool = pool().await;
    let app = app(pool.clone(), 100);
    let secret = enrolled_admin(&app).await;

    assert_eq!(remember_secs(&app).await, serde_json::json!(2_592_000));

    let (max_age, stored, _) = sign_in(&app, &pool, &secret, None).await;
    assert_eq!((max_age, stored), (3_600, 3_600 * 1_000_000_000));
    let (max_age, stored, _) = sign_in(&app, &pool, &secret, Some(false)).await;
    assert_eq!((max_age, stored), (3_600, 3_600 * 1_000_000_000));

    let (max_age, stored, pair) = sign_in(&app, &pool, &secret, Some(true)).await;
    assert_eq!((max_age, stored), (2_592_000, REMEMBER_NS));
    let resp = send(
        &app,
        Request::builder()
            .uri("/auth/me")
            .header(header::COOKIE, pair)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "the remembered session works"
    );
}

/// With the option off (`SESSION_REMEMBER_TTL_SECS=0`) the form is told so, and
/// a login that asks to be remembered anyway gets the ordinary length.
#[tokio::test]
#[ignore]
async fn with_the_option_off_asking_to_be_remembered_changes_nothing() {
    let _serial = DB_SERIAL.lock().await;
    let pool = pool().await;
    let app = app_remembering(pool.clone(), 100, None);
    let secret = enrolled_admin(&app).await;

    assert_eq!(remember_secs(&app).await, serde_json::Value::Null);
    let (max_age, stored, _) = sign_in(&app, &pool, &secret, Some(true)).await;
    assert_eq!((max_age, stored), (3_600, 3_600 * 1_000_000_000));
}

/// App with the MFA dev bypass ARMED — `AUTH_DEV_BYPASS_MFA=true` resolved on
/// a paper deployment. Separate constructor so the default `app()` keeps
/// proving the secure path.
fn app_with_mfa_bypass(pool: sqlx::PgPool) -> Router {
    let auth_state = AuthState {
        pool: pool.clone(),
        limiter: Arc::new(Mutex::new(RateLimiter::new(100, WIN))),
        cookie_secure: false,
        session_ttl_ns: 3_600 * 1_000_000_000,
        remember_ttl_ns: Some(REMEMBER_NS),
        mfa_bypass: true,
    };
    let mw_state = AuthMwState {
        pool,
        csrf_exempt_prefixes: Arc::new(Vec::new()),
        bot_service_token: Arc::new(None),
        read_service_token: Arc::new(None),
    };
    build_router(auth_state, mw_state, Router::new())
}

/// With the bypass armed: the TOTP factor is skipped — including the
/// enrollment gate, so a freshly `setup` user logs straight in — but the
/// PASSWORD is still verified. That second half is the whole safety claim.
#[tokio::test]
#[ignore]
async fn the_dev_bypass_skips_totp_but_never_the_password() {
    let _serial = DB_SERIAL.lock().await;
    let pool = pool().await;
    let app = app_with_mfa_bypass(pool);

    let resp = post_json(
        &app,
        "/auth/setup",
        serde_json::json!({"username":"admin","password":"pw"}),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);

    // Never confirmed MFA, and the code is garbage. Both are waived.
    let resp = post_json(
        &app,
        "/auth/login",
        serde_json::json!({"username":"admin","password":"pw","code":"000000"}),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "the bypass should waive both the enrollment gate and the code"
    );
    assert!(
        resp.headers().get(header::SET_COOKIE).is_some(),
        "a bypassed login must still mint a real session"
    );

    // The password is NOT bypassed.
    let resp = post_json(
        &app,
        "/auth/login",
        serde_json::json!({"username":"admin","password":"WRONG","code":"000000"}),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "the bypass must skip one factor, not authentication"
    );

    // An unknown user is still refused.
    let resp = post_json(
        &app,
        "/auth/login",
        serde_json::json!({"username":"nobody","password":"pw","code":"000000"}),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

/// App with a configured `BOT_SERVICE_TOKEN` and a stub protected `/orders`,
/// no CSRF-exempt prefixes — isolates the bearer-token branch from the
/// webhook-exemption path exercised by `app()`.
fn app_with_bot_token(pool: sqlx::PgPool, token: &str) -> Router {
    let auth_state = AuthState {
        pool: pool.clone(),
        limiter: Arc::new(Mutex::new(RateLimiter::new(100, WIN))),
        cookie_secure: false,
        session_ttl_ns: 3_600 * 1_000_000_000,
        remember_ttl_ns: Some(REMEMBER_NS),
        mfa_bypass: false,
    };
    let mw_state = AuthMwState {
        pool,
        csrf_exempt_prefixes: Arc::new(Vec::new()),
        bot_service_token: Arc::new(Some(token.to_string())),
        read_service_token: Arc::new(Some(READ_TOKEN.to_string())),
    };
    let protected_extra = Router::new().route(
        "/orders",
        post(|| async { StatusCode::OK }).get(|| async { StatusCode::OK }),
    );
    build_router(auth_state, mw_state, protected_extra)
}

const READ_TOKEN: &str = "read-secret-456";

/// The read-only token (telegram-bot's) reads a protected route and is
/// refused 403 on the order route, before any handler runs.
#[tokio::test]
#[ignore]
async fn the_read_only_token_reads_but_cannot_place_an_order() {
    let _serial = DB_SERIAL.lock().await;
    let pool = pool().await;
    let app = app_with_bot_token(pool, "bot-secret-123");
    let req = |m: &str| {
        Request::builder()
            .method(m)
            .uri("/orders")
            .header(header::AUTHORIZATION, format!("Bearer {READ_TOKEN}"))
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(send(&app, req("GET")).await.status(), StatusCode::OK);
    for m in ["POST", "PUT", "PATCH", "DELETE"] {
        assert_eq!(
            send(&app, req(m)).await.status(),
            StatusCode::FORBIDDEN,
            "{m}"
        );
    }
}

#[tokio::test]
#[ignore]
async fn valid_bearer_token_reaches_the_handler_with_no_cookie_or_csrf() {
    let _serial = DB_SERIAL.lock().await;
    let pool = pool().await;
    let app = app_with_bot_token(pool, "bot-secret-123");
    let resp = send(
        &app,
        Request::builder()
            .method("POST")
            .uri("/orders")
            .header(header::AUTHORIZATION, "Bearer bot-secret-123")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
#[ignore]
async fn wrong_bearer_token_is_401_and_missing_bearer_falls_back_to_session_flow() {
    let _serial = DB_SERIAL.lock().await;
    let pool = pool().await;
    let app = app_with_bot_token(pool, "bot-secret-123");

    let resp = send(
        &app,
        Request::builder()
            .method("POST")
            .uri("/orders")
            .header(header::AUTHORIZATION, "Bearer wrong-token")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // No Authorization header at all -> falls through to the session flow,
    // which rejects for the usual (missing-cookie) reason, not a token reason.
    let resp = send(
        &app,
        Request::builder()
            .method("POST")
            .uri("/orders")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}
