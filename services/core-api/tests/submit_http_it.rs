//! Postgres-gated tests of `POST /orders` through the real `place` handler.
//! Run with a throwaway postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test submit_http_it -- --ignored --test-threads=1`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use core_api::risk::context::RiskLimits;
use core_api::risk::gap_stats::GapStatsCache;
use core_api::risk::shortability::ShortabilityCache;
use core_api::submit::alpaca::TradingClient;
use core_api::submit::{router, SubmitState};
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

/// A stub Alpaca that counts `GET /v2/account`. The overnight gap check is the
/// only thing on the `place` path that reads the account before submission, so
/// a hit here means the gap check ran.
async fn spawn_counting_stub(account_hits: Arc<AtomicUsize>) -> String {
    let app = Router::new().route(
        "/v2/account",
        get(move || {
            let hits = account_hits.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                Json(json!({ "equity": "32000", "last_equity": "32000" }))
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

/// A malformed `client_order_id` is a caller bug, and it must be refused BEFORE
/// the overnight gap check (F-11) runs.
///
/// Found live on 2026-09-11: the gap check ran first, so an operator order with
/// a malformed id logged "operator order exceeds the overnight gap budget;
/// allowed" and was then rejected. The warning, and the `overnight_gap_unknown`
/// counter, counted an order that never went anywhere -- and the check spent a
/// broker call and two queries on a request that was already dead.
#[tokio::test]
#[ignore]
async fn a_malformed_client_order_id_is_refused_before_the_gap_check_runs() {
    let pool = pool().await;
    let account_hits = Arc::new(AtomicUsize::new(0));
    let base = spawn_counting_stub(account_hits.clone()).await;

    let state = SubmitState {
        pool: pool.clone(),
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
        // Some, so the gap check does real work up to the account read: a None
        // marketdata pool short-circuits to Unknown before touching the broker,
        // and would make this test pass whatever the order of the checks.
        marketdata_pool: Some(pool),
        overnight_gap_kill_pct: Decimal::from(5),
    };

    let body = json!({
        "instrument_id": "SOXL.US",
        "side": "buy",
        "order_type": "limit",
        "qty": "250",
        "limit_price": "60",
        "time_in_force": "day",
        "client_order_id": "not-a-uuid",
    });
    let resp = router(state)
        .oneshot(
            Request::post("/orders")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();

    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&bytes);
    // 422 with a `bad_client_order_id` violation is the handler's existing
    // refusal for a malformed key (`submit::http::bad_client_order_id`).
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "body: {text}");
    assert!(text.contains("bad_client_order_id"), "body: {text}");
    assert_eq!(
        account_hits.load(Ordering::SeqCst),
        0,
        "the overnight gap check read the account for an order with a malformed \
         client_order_id: it ran before id validation"
    );
}
