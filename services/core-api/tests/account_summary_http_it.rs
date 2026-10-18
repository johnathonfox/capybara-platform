//! Postgres-gated tests of `GET /account/summary` (gap #24) through the real
//! submit router, against a stub Alpaca serving the CAPTURED account frame.
//! Run with a throwaway postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test account_summary_http_it -- --ignored --test-threads=1`.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use core_api::risk::asset::AssetCache;
use core_api::risk::context::RiskLimits;
use core_api::risk::gap_stats::GapStatsCache;
use core_api::submit::alpaca::TradingClient;
use core_api::submit::{router, SubmitState};
use rust_decimal::Decimal;
use serde_json::Value;
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    pool
}

/// The captured `GET /v2/account` frame, optionally edited.
fn captured_account() -> Value {
    serde_json::from_str(include_str!("fixtures/alpaca_account.json")).unwrap()
}

/// A stub Alpaca answering `GET /v2/account` with `body`, or a 500.
async fn spawn_broker(body: Option<Value>) -> String {
    let app = Router::new().route(
        "/v2/account",
        get(move || {
            let body = body.clone();
            async move {
                match body {
                    Some(b) => Ok(Json(b)),
                    None => Err(StatusCode::INTERNAL_SERVER_ERROR),
                }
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

fn state(pool: sqlx::PgPool, base: String) -> SubmitState {
    SubmitState {
        pool,
        client: Arc::new(TradingClient::new(
            base.clone(),
            base,
            "stub-key".to_string(),
            "stub-secret".to_string(),
            Duration::from_millis(1),
            Duration::from_secs(10),
            Duration::from_secs(5),
        )),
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
    }
}

async fn get_summary(state: SubmitState) -> (StatusCode, Value) {
    let resp = router(state)
        .oneshot(
            Request::get("/account/summary")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
#[ignore]
async fn the_summary_serves_the_captured_account_with_money_as_strings() {
    let pool = pool().await;
    let base = spawn_broker(Some(captured_account())).await;
    let (status, body) = get_summary(state(pool, base)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["buying_power"], "64637.62", "{body}");
    assert_eq!(body["cash"], "32318.81", "{body}");
    assert_eq!(body["status"], "ACTIVE", "{body}");
    assert!(
        body["pattern_day_trader"].is_null(),
        "absent, not false: {body}"
    );
    assert_eq!(body["trading_blocked"], false, "{body}");
}

#[tokio::test]
#[ignore]
async fn a_blocked_account_says_so() {
    let pool = pool().await;
    let mut frame = captured_account();
    frame["trading_blocked"] = Value::Bool(true);
    let base = spawn_broker(Some(frame)).await;
    let (status, body) = get_summary(state(pool, base)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["trading_blocked"], true, "{body}");
}

#[tokio::test]
#[ignore]
async fn a_broker_failure_is_a_502_never_zeros() {
    let pool = pool().await;
    let base = spawn_broker(None).await;
    let (status, body) = get_summary(state(pool, base)).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap_or_default()
            .starts_with("get_account:"),
        "{body}"
    );
    assert!(
        body.get("buying_power").is_none(),
        "no figures on failure: {body}"
    );
}
