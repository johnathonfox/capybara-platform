//! Postgres-gated tests of who may reach the `/admin/*` routes, driven through
//! the real `admin::router` against a stub broker. Run with a throwaway
//! postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test admin_http_it -- --ignored --test-threads=1`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::delete;
use axum::{Json, Router};
use core_api::admin::{panic_guard::PanicGuard, router, AdminState};
use core_api::auth::session::{AuthedUser, ROLE_ADMIN, ROLE_SERVICE};
use core_api::risk::context::RiskLimits;
use core_api::risk::gap_stats::GapStatsCache;
use core_api::risk::shortability::ShortabilityCache;
use core_api::submit::alpaca::TradingClient;
use core_api::submit::SubmitState;
use rust_decimal::Decimal;
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    pool
}

/// A stub Alpaca whose account-wide `DELETE /v2/orders` counts its calls and
/// cancels nothing. Nothing here can reach a real broker.
async fn spawn_cancel_all_stub(hits: Arc<AtomicUsize>) -> String {
    let app = Router::new().route(
        "/v2/orders",
        delete(move || {
            let hits = hits.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                Json(json!([]))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app.into_make_service())
            .await
            .unwrap();
    });
    format!("http://{addr}")
}

fn admin_state(pool: sqlx::PgPool, base: String) -> AdminState {
    AdminState {
        submit: SubmitState {
            pool,
            client: Arc::new(TradingClient::new(
                base.clone(),
                base,
                "stub-key".to_string(),
                "stub-secret".to_string(),
                Duration::from_millis(1),
                Duration::from_secs(5),
                Duration::from_secs(5),
            )),
            // `connect` only builds a client config; nothing here emits.
            producer: Arc::new(bus::Producer::connect("localhost:9092").unwrap()),
            registry: Arc::new(contracts::registry::Registry::load_default().unwrap()),
            limits: RiskLimits {
                max_notional: Decimal::from(25_000),
                max_qty: None,
            },
            max_quote_age_ns: 30_000_000_000,
            shortability: Arc::new(ShortabilityCache::new(Duration::from_secs(60))),
            quote_cache: None,
            gap_stats: Arc::new(GapStatsCache::new(
                Duration::from_secs(300),
                100,
                Duration::from_secs(60 * 60 * 24 * 30),
            )),
            marketdata_pool: None,
            overnight_gap_kill_pct: Decimal::from(5),
        },
        panic_guard: Arc::new(PanicGuard::new(60_000_000_000)),
    }
}

async fn post_as(state: AdminState, uri: &str, role: &str) -> StatusCode {
    let mut req = Request::post(uri)
        .header("content-type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    req.extensions_mut().insert(AuthedUser {
        username: format!("it-{role}"),
        role: role.to_string(),
        csrf_token: String::new(),
    });
    router(state).oneshot(req).await.unwrap().status()
}

/// #98. `mcp-server` reaches core-api with `BOT_SERVICE_TOKEN`, which
/// `require_auth` admits as role `service`, and its `cancel_all_orders` tool
/// posts to this route. `require_admin` refused that role, so with
/// `MCP_ACTIONS_ENABLED=true` the tool was advertised and could only ever
/// answer `forbidden`. The service principal must reach the broker call.
#[tokio::test]
#[ignore]
async fn the_service_principal_can_cancel_all_orders() {
    let hits = Arc::new(AtomicUsize::new(0));
    let base = spawn_cancel_all_stub(hits.clone()).await;
    let state = admin_state(pool().await, base);

    assert_eq!(
        post_as(state, "/admin/orders/cancel-all", ROLE_SERVICE).await,
        StatusCode::OK
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1, "the broker cancel ran");
}

/// #98, the other MCP emergency tool. The flatten itself enumerates the
/// ledger, so this asserts the guard only: past it the handler answers 200
/// with a summary whatever the book holds.
#[tokio::test]
#[ignore]
async fn the_service_principal_can_flatten_all_positions() {
    let hits = Arc::new(AtomicUsize::new(0));
    let base = spawn_cancel_all_stub(hits).await;
    let state = admin_state(pool().await, base);

    assert_eq!(
        post_as(state, "/admin/positions/flatten-all", ROLE_SERVICE).await,
        StatusCode::OK
    );
}

/// What #98 must NOT widen. `/admin/panic` is not an MCP tool and stays
/// admin-only, and a non-admin human is still refused everywhere.
#[tokio::test]
#[ignore]
async fn panic_stays_admin_only_and_a_non_admin_human_is_still_refused() {
    let hits = Arc::new(AtomicUsize::new(0));
    let base = spawn_cancel_all_stub(hits.clone()).await;
    let pool = pool().await;

    assert_eq!(
        post_as(
            admin_state(pool.clone(), base.clone()),
            "/admin/panic",
            ROLE_SERVICE
        )
        .await,
        StatusCode::FORBIDDEN
    );
    for uri in [
        "/admin/orders/cancel-all",
        "/admin/positions/flatten-all",
        "/admin/panic",
    ] {
        assert_eq!(
            post_as(admin_state(pool.clone(), base.clone()), uri, "trader").await,
            StatusCode::FORBIDDEN,
            "{uri}"
        );
    }
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "no refused call reached the broker"
    );

    // And the admin still gets through.
    assert_eq!(
        post_as(
            admin_state(pool, base),
            "/admin/orders/cancel-all",
            ROLE_ADMIN
        )
        .await,
        StatusCode::OK
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}
