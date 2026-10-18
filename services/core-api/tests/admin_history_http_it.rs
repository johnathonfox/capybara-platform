//! Gap #82: `GET /admin/actions` serves the sweep audit, admin only, and
//! what a real sweep writes comes back through it verbatim. Postgres-gated:
//! `SUBMIT_TEST_URL=... cargo test -p core-api --test admin_history_http_it -- --ignored --test-threads=1`.
//! Every test TRUNCATEs `admin_actions`, so they cannot run in parallel.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::delete;
use axum::{Json, Router};
use core_api::admin::{history, panic_guard::PanicGuard, router, AdminState};
use core_api::auth::session::{AuthedUser, ROLE_ADMIN, ROLE_SERVICE};
use core_api::risk::asset::AssetCache;
use core_api::risk::context::RiskLimits;
use core_api::risk::gap_stats::GapStatsCache;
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
    sqlx::query("TRUNCATE admin_actions")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

/// Copied from `admin_http_it.rs` (test files cannot share helpers).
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
            assets: Arc::new(AssetCache::new(Duration::from_secs(60))),
            dynamic_equities: false,
            bot_followed_equities: false,
            quote_cache: None,
            gap_stats: Arc::new(GapStatsCache::new(
                Duration::from_secs(300),
                100,
                Duration::from_secs(60 * 60 * 24 * 30),
            )),
            marketdata_pool: None,
            overnight_gap_kill_pct: Decimal::from(5),
            open_orders: Arc::new(core_api::submit::open_orders_cache::OpenOrdersCache::new(
                Duration::from_secs(60),
            )),
        },
        panic_guard: Arc::new(PanicGuard::new(60_000_000_000)),
    }
}

fn user(role: &str) -> AuthedUser {
    AuthedUser {
        username: format!("it-{role}"),
        role: role.to_string(),
        csrf_token: String::new(),
    }
}

async fn get_as(
    pool: &sqlx::PgPool,
    uri: &str,
    role: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let mut req = Request::get(uri).body(Body::empty()).unwrap();
    if let Some(r) = role {
        req.extensions_mut().insert(user(r));
    }
    let resp = history::router(pool.clone()).oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

#[tokio::test]
#[ignore]
async fn only_an_admin_may_read_the_sweep_history() {
    let pool = pool().await;
    assert_eq!(
        get_as(&pool, "/admin/actions", Some(ROLE_ADMIN)).await.0,
        StatusCode::OK
    );
    for role in [Some(ROLE_SERVICE), Some("trader"), None] {
        assert_eq!(
            get_as(&pool, "/admin/actions", role).await.0,
            StatusCode::FORBIDDEN,
            "{role:?}"
        );
    }
}

/// What the real sweep writes is what the history serves: through
/// `admin::router`'s cancel-all, once as the MCP service principal (which
/// names itself with `x-capybara-caller`) and once as an admin.
#[tokio::test]
#[ignore]
async fn a_real_cancel_all_appears_in_the_history_newest_first() {
    let pool = pool().await;
    let hits = Arc::new(AtomicUsize::new(0));
    let base = spawn_cancel_all_stub(hits.clone()).await;
    let state = admin_state(pool.clone(), base);

    let mut req = Request::post("/admin/orders/cancel-all")
        .header("content-type", "application/json")
        .header("x-capybara-caller", "mcp-server")
        .body(Body::from("{}"))
        .unwrap();
    req.extensions_mut().insert(user(ROLE_SERVICE));
    assert_eq!(
        router(state.clone()).oneshot(req).await.unwrap().status(),
        StatusCode::OK
    );

    let mut req = Request::post("/admin/orders/cancel-all")
        .header("content-type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    req.extensions_mut().insert(user(ROLE_ADMIN));
    assert_eq!(
        router(state).oneshot(req).await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    let (status, json) = get_as(&pool, "/admin/actions?limit=10", Some(ROLE_ADMIN)).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["total"], 2);
    let actions = json["actions"].as_array().unwrap();
    assert_eq!(actions[0]["username"], "it-admin");
    assert_eq!(actions[1]["username"], "it-service (caller: mcp-server)");
    for a in actions {
        assert_eq!(a["action"], "cancel_all");
        assert_eq!(a["result"]["unprotected"], json!([]), "{a}");
    }
    assert!(actions[0]["id"].as_i64() > actions[1]["id"].as_i64());

    let (_, json) = get_as(&pool, "/admin/actions?limit=1", Some(ROLE_ADMIN)).await;
    assert_eq!(json["actions"].as_array().unwrap().len(), 1);
    assert_eq!(json["total"], 2);
}
