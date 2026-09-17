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
        open_orders: Arc::new(core_api::submit::open_orders_cache::OpenOrdersCache::new(
            Duration::from_secs(60),
        )),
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

// --- #78: a place_order error is resolved against the broker, not assumed ---

/// What the stub broker does, switchable between requests.
#[derive(Clone)]
struct BrokerScript {
    /// 0 = `POST /v2/orders` answers 500 (every SDK retry), 1 = accepts.
    place_ok: Arc<AtomicUsize>,
    /// `GET /v2/orders:by_client_order_id`: 0 = 404, 1 = found, 2 = 500.
    lookup: Arc<AtomicUsize>,
    place_hits: Arc<AtomicUsize>,
}

impl BrokerScript {
    fn new(place_ok: usize, lookup: usize) -> Self {
        Self {
            place_ok: Arc::new(AtomicUsize::new(place_ok)),
            lookup: Arc::new(AtomicUsize::new(lookup)),
            place_hits: Arc::new(AtomicUsize::new(0)),
        }
    }
}

/// A REAL captured Alpaca order (`tests/fixtures/alpaca_orders.json`), re-keyed
/// to the client order id under test. Captured frames, never hand-written ones.
fn captured_order(client_order_id: &str) -> serde_json::Value {
    let orders: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("fixtures/alpaca_orders.json")).unwrap();
    let mut o = orders[0].clone();
    o["client_order_id"] = json!(client_order_id);
    o["id"] = json!("broker-order-78");
    o
}

async fn spawn_scripted_broker(script: BrokerScript) -> String {
    use axum::extract::Query;
    use axum::routing::post;
    use std::collections::HashMap;

    let place = script.clone();
    let lookup = script.clone();
    let app = Router::new()
        .route(
            "/v2/orders",
            post(move |Json(body): Json<serde_json::Value>| {
                let s = place.clone();
                async move {
                    s.place_hits.fetch_add(1, Ordering::SeqCst);
                    if s.place_ok.load(Ordering::SeqCst) == 1 {
                        let coid = body["client_order_id"].as_str().unwrap_or_default();
                        Ok(Json(captured_order(coid)))
                    } else {
                        Err(StatusCode::INTERNAL_SERVER_ERROR)
                    }
                }
            }),
        )
        .route(
            "/v2/orders:by_client_order_id",
            get(move |Query(q): Query<HashMap<String, String>>| {
                let s = lookup.clone();
                async move {
                    match s.lookup.load(Ordering::SeqCst) {
                        1 => Ok(Json(captured_order(&q["client_order_id"]))),
                        2 => Err(StatusCode::INTERNAL_SERVER_ERROR),
                        _ => Err(StatusCode::NOT_FOUND),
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

fn scripted_state(pool: sqlx::PgPool, base: String) -> SubmitState {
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
        shortability: Arc::new(ShortabilityCache::new(Duration::from_secs(60))),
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

fn crypto_order(client_order_id: &str) -> serde_json::Value {
    json!({
        "instrument_id": "BTC-USD.X",
        "side": "buy",
        "order_type": "limit",
        "qty": "0.001",
        "limit_price": "60000",
        "time_in_force": "gtc",
        "client_order_id": client_order_id,
    })
}

async fn post_order(
    state: SubmitState,
    body: &serde_json::Value,
) -> (StatusCode, serde_json::Value) {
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
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

/// This file's `pool()` does not truncate, so each test clears its own key.
async fn fresh(pool: &sqlx::PgPool, client_order_id: &str) {
    sqlx::query("DELETE FROM order_submissions WHERE client_order_id = $1")
        .bind(client_order_id)
        .execute(pool)
        .await
        .unwrap();
}

async fn row_status(pool: &sqlx::PgPool, client_order_id: &str) -> (String, Option<String>) {
    let row: (String, Option<String>) = sqlx::query_as(
        "SELECT status, broker_order_id FROM order_submissions WHERE client_order_id = $1",
    )
    .bind(client_order_id)
    .fetch_one(pool)
    .await
    .unwrap();
    row
}

/// #78. Alpaca accepted the order but the response was a 5xx (and the SDK's
/// same-key retries were refused). The order is LIVE. Recording it `failed`
/// told the operator nothing was placed, inviting a second order under a new
/// key. The handler must ask the broker by client_order_id and record the truth.
#[tokio::test]
#[ignore]
async fn a_place_error_for_an_order_the_broker_holds_is_recorded_submitted() {
    let pool = pool().await;
    let script = BrokerScript::new(0, 1);
    let base = spawn_scripted_broker(script.clone()).await;
    let coid = "capy-78000000-0000-4000-8000-000000000001";
    fresh(&pool, coid).await;

    let (status, body) = post_order(scripted_state(pool.clone(), base), &crypto_order(coid)).await;

    assert_eq!(status, StatusCode::ACCEPTED, "body: {body}");
    assert_eq!(body["status"], "submitted", "body: {body}");
    assert_eq!(body["broker_order_id"], "broker-order-78", "body: {body}");
    assert_eq!(
        row_status(&pool, coid).await,
        ("submitted".to_string(), Some("broker-order-78".to_string()))
    );
}

/// #154 review. A placement must invalidate the shared open-orders list behind
/// `GET /orders/working`, so no bot is ever served a list that predates an
/// order just placed -- that would read as "nothing working" and re-enter.
/// Invalidated whatever the outcome: an error can follow an accepted order.
#[tokio::test]
#[ignore]
async fn a_placement_invalidates_the_cached_open_orders() {
    for (place_ok, coid) in [
        (1, "capy-15400000-0000-4000-8000-000000000001"),
        (0, "capy-15400000-0000-4000-8000-000000000002"),
    ] {
        let pool = pool().await;
        let script = BrokerScript::new(place_ok, 1);
        let base = spawn_scripted_broker(script.clone()).await;
        fresh(&pool, coid).await;
        let state = scripted_state(pool.clone(), base);
        let reads = Arc::new(AtomicUsize::new(0));
        // Read exactly as `GET /orders/working` does: keyed on the client's
        // mutation generation.
        let read = || {
            let reads = reads.clone();
            let cache = state.open_orders.clone();
            let client = state.client.clone();
            async move {
                cache
                    .get_or_fetch(
                        || client.mutation_generation(),
                        || async move {
                            reads.fetch_add(1, Ordering::SeqCst);
                            Ok::<_, ()>(Vec::new())
                        },
                    )
                    .await
                    .unwrap();
            }
        };
        read().await;
        read().await;
        assert_eq!(reads.load(Ordering::SeqCst), 1, "cached before the order");

        post_order(state.clone(), &crypto_order(coid)).await;

        read().await;
        assert_eq!(
            reads.load(Ordering::SeqCst),
            2,
            "place_ok={place_ok}: the list that predates the order was served"
        );
    }
}

/// #78. The broker positively has no order under this key: nothing was placed,
/// so `failed` is true -- and a same-key retry (#82) must actually RE-SEND,
/// not echo the failure forever.
#[tokio::test]
#[ignore]
async fn a_confirmed_failure_is_failed_and_a_same_key_retry_re_sends_it() {
    let pool = pool().await;
    let script = BrokerScript::new(0, 0);
    let base = spawn_scripted_broker(script.clone()).await;
    let coid = "capy-78000000-0000-4000-8000-000000000002";
    fresh(&pool, coid).await;

    let (status, body) = post_order(
        scripted_state(pool.clone(), base.clone()),
        &crypto_order(coid),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "body: {body}");
    assert_eq!(row_status(&pool, coid).await.0, "failed");

    // The broker recovers; the operator presses "Retry (same key)".
    script.place_ok.store(1, Ordering::SeqCst);
    let hits_before = script.place_hits.load(Ordering::SeqCst);
    let (status, body) = post_order(scripted_state(pool.clone(), base), &crypto_order(coid)).await;

    assert_eq!(status, StatusCode::ACCEPTED, "body: {body}");
    assert_eq!(body["status"], "submitted", "body: {body}");
    assert!(
        script.place_hits.load(Ordering::SeqCst) > hits_before,
        "the retry must reach the broker, not echo the old failure"
    );
    assert_eq!(row_status(&pool, coid).await.0, "submitted");
}

/// A same-key retry with a DIFFERENT order body must never be placed under the
/// old key: the stored request describes the first order.
#[tokio::test]
#[ignore]
async fn a_same_key_retry_with_a_different_body_is_refused() {
    let pool = pool().await;
    let script = BrokerScript::new(0, 0);
    let base = spawn_scripted_broker(script.clone()).await;
    let coid = "capy-78000000-0000-4000-8000-000000000003";
    fresh(&pool, coid).await;

    post_order(
        scripted_state(pool.clone(), base.clone()),
        &crypto_order(coid),
    )
    .await;
    assert_eq!(row_status(&pool, coid).await.0, "failed");

    script.place_ok.store(1, Ordering::SeqCst);
    let hits_before = script.place_hits.load(Ordering::SeqCst);
    let mut changed = crypto_order(coid);
    changed["qty"] = json!("0.5");
    let (status, body) = post_order(scripted_state(pool.clone(), base), &changed).await;

    assert_eq!(status, StatusCode::CONFLICT, "body: {body}");
    assert_eq!(
        script.place_hits.load(Ordering::SeqCst),
        hits_before,
        "a different order must not reach the broker under a reused key"
    );
    assert_eq!(row_status(&pool, coid).await.0, "failed");
}

/// The broker could not be asked either: the outcome is UNKNOWN. The row stays
/// `pending` so reconcile resolves it against broker truth, and the response
/// says so rather than claiming failure.
#[tokio::test]
#[ignore]
async fn an_unresolvable_place_error_leaves_the_row_pending() {
    let pool = pool().await;
    let script = BrokerScript::new(0, 2);
    let base = spawn_scripted_broker(script.clone()).await;
    let coid = "capy-78000000-0000-4000-8000-000000000004";
    fresh(&pool, coid).await;

    let (status, body) = post_order(scripted_state(pool.clone(), base), &crypto_order(coid)).await;

    assert_eq!(status, StatusCode::BAD_GATEWAY, "body: {body}");
    assert_eq!(body["outcome"], "unknown", "body: {body}");
    assert_eq!(row_status(&pool, coid).await.0, "pending");
}
