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
use core_api::risk::asset::AssetCache;
use core_api::risk::context::RiskLimits;
use core_api::risk::gap_stats::GapStatsCache;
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
/// the overnight gap check (F-11) runs. The check is armed to read the account
/// (a marketdata pool and a Known statistic), so a hit means it ran.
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
        assets: Arc::new(AssetCache::new(Duration::from_secs(60))),
        dynamic_equities: false,
        bot_followed_equities: false,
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
    // And a Known statistic, seeded into the gate's own cache: since F-22 the
    // gate answers Unknown before the account read whenever the statistic is
    // not Known (this pool holds no `instrument_gap_stats`), which would also
    // make this test pass whatever the order of the checks.
    let seeded = state
        .gap_stats
        .get_or_fetch("SOXL.US", false, || async {
            Some(core_api::risk::gap_stats::GapRow {
                p1_gap_pct: Decimal::new(-1444, 2),
                p99_gap_pct: Some(Decimal::new(1120, 2)),
                sample_count: 500,
                age: Duration::from_secs(86_400),
            })
        })
        .await;
    assert!(
        matches!(seeded, core_api::risk::gap_stats::GapStat::Known { .. }),
        "{seeded:?}"
    );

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
    lookup_hits: Arc<AtomicUsize>,
}

impl BrokerScript {
    fn new(place_ok: usize, lookup: usize) -> Self {
        Self {
            place_ok: Arc::new(AtomicUsize::new(place_ok)),
            lookup: Arc::new(AtomicUsize::new(lookup)),
            place_hits: Arc::new(AtomicUsize::new(0)),
            lookup_hits: Arc::new(AtomicUsize::new(0)),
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
                    s.lookup_hits.fetch_add(1, Ordering::SeqCst);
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

/// F-18. A `protective_stop_px` the fill trigger would act on wrongly is
/// refused at the boundary: a 400, before the write-ahead (so no
/// idempotency key is reserved), and before any broker call.
#[tokio::test]
#[ignore]
async fn a_refused_protective_stop_reserves_no_key_and_reaches_no_broker() {
    let pool = pool().await;
    let script = BrokerScript::new(1, 0);
    let base = spawn_scripted_broker(script.clone()).await;
    let cases = [
        (
            "capy-f1800000-0000-4000-8000-000000000001",
            json!({
                "instrument_id": "BTC-USD.X", "side": "sell", "order_type": "market",
                "qty": "0.001", "time_in_force": "gtc", "protective_stop_px": "70000",
            }),
        ),
        (
            "capy-f1800000-0000-4000-8000-000000000002",
            json!({
                "instrument_id": "AAPL.US", "side": "buy", "order_type": "limit",
                "qty": "1", "limit_price": "190", "time_in_force": "day",
                "protective_stop_px": "195",
            }),
        ),
    ];
    for (coid, mut body) in cases {
        fresh(&pool, coid).await;
        body["client_order_id"] = json!(coid);
        let (status, resp) = post_order(scripted_state(pool.clone(), base.clone()), &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{coid}: {resp}");
        let rows: (i64,) =
            sqlx::query_as("SELECT count(*) FROM order_submissions WHERE client_order_id = $1")
                .bind(coid)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(rows.0, 0, "{coid}: no key reserved");
    }
    assert_eq!(
        script.place_hits.load(Ordering::SeqCst),
        0,
        "no broker placement"
    );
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

// ---- Gap #11: the on-demand broker lookup for an unconfirmed submission ---

/// The lookup through the real router. The router mounts no auth, so the
/// principal is injected as `require_auth` would; `None` sends none.
async fn lookup(
    state: SubmitState,
    client_order_id: &str,
    role: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let mut req = Request::get(format!("/orders/submissions/{client_order_id}/broker"))
        .body(Body::empty())
        .unwrap();
    if let Some(role) = role {
        req.extensions_mut()
            .insert(core_api::auth::session::AuthedUser {
                username: "op".into(),
                role: role.into(),
                csrf_token: String::new(),
            });
    }
    let resp = router(state).oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(json!(null)),
    )
}

/// A row left `pending` by the real unknown-outcome path, then asked about.
/// The lookup answers and never writes the row.
#[tokio::test]
#[ignore]
async fn the_broker_lookup_answers_for_a_pending_row_and_never_writes_it() {
    let pool = pool().await;
    let script = BrokerScript::new(0, 2);
    let base = spawn_scripted_broker(script.clone()).await;
    let coid = "capy-11000000-0000-4000-8000-000000000001";
    fresh(&pool, coid).await;
    let (status, _) = post_order(
        scripted_state(pool.clone(), base.clone()),
        &crypto_order(coid),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(row_status(&pool, coid).await.0, "pending");
    let st = scripted_state(pool.clone(), base);

    // Held at the broker: placed, whatever the row says; the row stays put.
    script.lookup.store(1, Ordering::SeqCst);
    let (status, body) = lookup(st.clone(), coid, Some("admin")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["at_broker"], true, "{body}");
    assert_eq!(body["conclusive"], true, "{body}");
    assert_eq!(body["broker_order_id"], "broker-order-78");
    assert_eq!(row_status(&pool, coid).await.0, "pending");

    // Not held, and the row is fresh: it may still be in flight.
    script.lookup.store(0, Ordering::SeqCst);
    let (status, body) = lookup(st.clone(), coid, Some("admin")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (body["at_broker"].clone(), body["conclusive"].clone()),
        (json!(false), json!(false))
    );

    // Not held, and old enough: conclusive.
    sqlx::query("UPDATE order_submissions SET updated_at = now() - interval '1 hour' WHERE client_order_id = $1")
        .bind(coid)
        .execute(&pool)
        .await
        .unwrap();
    let (_, body) = lookup(st.clone(), coid, Some("trader")).await;
    assert_eq!(body["conclusive"], true, "{body}");
    assert_eq!(row_status(&pool, coid).await.0, "pending");

    // The broker cannot be asked: 502, fixed copy.
    script.lookup.store(2, Ordering::SeqCst);
    let (status, body) = lookup(st, coid, Some("admin")).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["error"], "broker lookup failed");
}

/// 400 / 404 / 409 / 403 all answer before any broker call.
#[tokio::test]
#[ignore]
async fn the_broker_lookup_refuses_without_asking_the_broker() {
    let pool = pool().await;
    let script = BrokerScript::new(1, 1);
    let base = spawn_scripted_broker(script.clone()).await;
    let placed = "capy-11000000-0000-4000-8000-000000000002";
    fresh(&pool, placed).await;
    let (status, _) = post_order(
        scripted_state(pool.clone(), base.clone()),
        &crypto_order(placed),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let st = scripted_state(pool.clone(), base);
    let before = script.lookup_hits.load(Ordering::SeqCst);

    let (status, _) = lookup(st.clone(), "capy-not-a-uuid", Some("admin")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let unknown = "capy-11000000-0000-4000-8000-000000000003";
    fresh(&pool, unknown).await;
    let (status, _) = lookup(st.clone(), unknown, Some("admin")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, body) = lookup(st.clone(), placed, Some("admin")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "nothing to ask: submission is submitted");
    for role in [Some("service"), None] {
        let (status, _) = lookup(st.clone(), placed, role).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{role:?}");
    }
    assert_eq!(script.lookup_hits.load(Ordering::SeqCst), before);
}

// ---- #168: the pre-close cancel happens under the lock ------------------
//
// A bot's crypto exit used to be two requests -- `/cancel-orders` then
// `/close` -- and only the second took the instrument lock. Between them the
// lock was free, the protection row had just been re-armed and the balance had
// just been released, which is the window the protection sweep armed a
// mid-close position through on 2026-09-16 08:01 ET.
//
// These pin the replacement: ONE request, `cancel_resting: true`, cancel and
// close inside the one lock hold -- and a cancel that fails refuses the close
// rather than pressing on.

/// A broker that models the reservation a resting crypto stop actually creates:
/// `qty_available` is 0 while the stop rests and the full quantity once it is
/// cancelled. Records the call sequence so ORDER can be asserted, not just
/// counts.
#[derive(Clone)]
struct ClosePathBroker {
    calls: Arc<std::sync::Mutex<Vec<String>>>,
    /// Whether a resting stop is reserving the balance right now.
    reserved: Arc<std::sync::atomic::AtomicBool>,
    /// `DELETE /v2/orders/{id}` fails, modelling a broker that will not release.
    cancel_fails: bool,
}

impl ClosePathBroker {
    fn new(reserved: bool, cancel_fails: bool) -> Self {
        Self {
            calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            reserved: Arc::new(std::sync::atomic::AtomicBool::new(reserved)),
            cancel_fails,
        }
    }
    fn seen(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
    fn log(&self, what: &str) {
        self.calls.lock().unwrap().push(what.to_string());
    }
}

/// The captured `BTCUSD` position (`tests/fixtures/alpaca_positions.json`),
/// with `qty_available` set to model the reservation. A real frame, re-keyed --
/// never a hand-written one.
fn captured_position(qty_available: &str) -> serde_json::Value {
    let positions: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("fixtures/alpaca_positions.json")).unwrap();
    let mut p = positions[0].clone();
    p["qty_available"] = json!(qty_available);
    p
}

async fn spawn_close_path_broker(broker: ClosePathBroker) -> String {
    use axum::extract::Path as AxPath;
    use axum::routing::delete;

    let pos = broker.clone();
    let list = broker.clone();
    let cancel = broker.clone();
    let place = broker.clone();
    let app = Router::new()
        .route(
            "/v2/positions/{symbol}",
            get(move |AxPath(symbol): AxPath<String>| {
                let b = pos.clone();
                async move {
                    b.log(&format!("position {symbol}"));
                    let qty = if b.reserved.load(Ordering::SeqCst) {
                        "0"
                    } else {
                        "0.00022948"
                    };
                    Json(captured_position(qty))
                }
            }),
        )
        .route(
            "/v2/orders",
            get(move || {
                let b = list.clone();
                async move {
                    b.log("list_orders");
                    let resting = if b.reserved.load(Ordering::SeqCst) {
                        vec![json!({
                            "id": "stop-leg-1",
                            "symbol": "BTC/USD",
                            "status": "new",
                            "side": "sell",
                            "order_type": "stop_limit"
                        })]
                    } else {
                        vec![]
                    };
                    Json(resting)
                }
            })
            .post(move |Json(body): Json<serde_json::Value>| {
                let b = place.clone();
                async move {
                    b.log("place");
                    let coid = body["client_order_id"].as_str().unwrap_or("capy-close");
                    Json(captured_order(coid))
                }
            }),
        )
        .route(
            "/v2/orders/{id}",
            delete(move |AxPath(id): AxPath<String>| {
                let b = cancel.clone();
                async move {
                    b.log(&format!("cancel {id}"));
                    if b.cancel_fails {
                        return StatusCode::INTERNAL_SERVER_ERROR;
                    }
                    // The reservation is released by the cancel, exactly as it
                    // is live -- which is the whole reason the close re-reads.
                    b.reserved.store(false, Ordering::SeqCst);
                    StatusCode::NO_CONTENT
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

/// Give the ledger a BTC position for the close to size against.
///
/// Idempotent: this file's `pool()` migrates but does NOT truncate, so a
/// leftover row from an earlier test in the same run would otherwise collide on
/// the primary key and, worse, double the net position under test.
async fn seed_btc_position(pool: &sqlx::PgPool) {
    sqlx::query("DELETE FROM oms_orders WHERE instrument_id = 'BTC-USD.X'")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO oms_orders (order_id, broker_order_id, instrument_id, side, status, origin, qty, filled_qty, ts_ns)
         VALUES ('entry-168','b-168','BTC-USD.X',1,4,1,'0.00022948','0.00022948'::numeric,0)")
        .execute(pool)
        .await
        .unwrap();
}

/// `scripted_state` with a QTY cap.
///
/// The close builds a crypto `market` order, and this stub serves no quote, so
/// the risk engine has no reference price to bound notional with and refuses
/// the order `unpriced_size` -- a real gate doing its job, but not the one
/// under test here. A qty cap is the other bound it accepts, and it is an
/// ordinary config knob rather than a test-only escape hatch.
fn close_state(pool: sqlx::PgPool, base: String) -> SubmitState {
    SubmitState {
        limits: RiskLimits {
            max_notional: Decimal::from(25_000),
            max_qty: Some(Decimal::from(1)),
        },
        ..scripted_state(pool, base)
    }
}

async fn post_close(state: SubmitState, body: Option<serde_json::Value>) -> (StatusCode, String) {
    let req = Request::builder()
        .method("POST")
        .uri("/positions/BTC-USD.X/close");
    let request = match body {
        Some(b) => req
            .header("content-type", "application/json")
            .body(Body::from(b.to_string()))
            .unwrap(),
        None => req.body(Body::empty()).unwrap(),
    };
    let resp = router(state).oneshot(request).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

/// `cancel_resting: true` cancels and then closes, in that order, in ONE
/// request -- so there is no moment between them in which the instrument lock
/// is free for the protection sweep to take (#168).
///
/// The `position` read after the cancel is what stops the old
/// `balance_is_reserved` branch firing a SECOND cancel: cancelling twice is
/// what killed three live equity closes on 2026-08-20 (`16bf4e4`).
#[tokio::test]
#[ignore]
async fn cancel_resting_cancels_then_closes_in_one_request() {
    let pool = pool().await;
    seed_btc_position(&pool).await;
    let broker = ClosePathBroker::new(true, false);
    let base = spawn_close_path_broker(broker.clone()).await;

    let (status, body) = post_close(
        close_state(pool, base),
        Some(json!({ "cancel_resting": true })),
    )
    .await;

    assert_eq!(status, StatusCode::ACCEPTED, "body: {body}");
    let seen = broker.seen();
    let cancels = seen.iter().filter(|c| c.starts_with("cancel ")).count();
    assert_eq!(cancels, 1, "exactly one cancel; saw {seen:?}");
    let cancel_at = seen.iter().position(|c| c.starts_with("cancel ")).unwrap();
    let place_at = seen.iter().position(|c| c == "place").unwrap();
    assert!(
        cancel_at < place_at,
        "the cancel must precede the close: {seen:?}"
    );
}

/// A cancel the broker refuses REFUSES THE CLOSE. The balance is still
/// reserved, so the close could not do anything anyway, and stopping here
/// leaves the stop resting: the position stays protected and the caller's next
/// bar retries. This is the rule that used to live in `bot-runtime`'s two-call
/// exit; #168 moved it to the only place that can still enforce it.
#[tokio::test]
#[ignore]
async fn a_refused_cancel_refuses_the_close_and_never_places() {
    let pool = pool().await;
    seed_btc_position(&pool).await;
    let broker = ClosePathBroker::new(true, true);
    let base = spawn_close_path_broker(broker.clone()).await;

    let (status, body) = post_close(
        close_state(pool, base),
        Some(json!({ "cancel_resting": true })),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_GATEWAY, "body: {body}");
    assert!(
        body.contains("position left protected"),
        "the refusal must say the stop is still resting: {body}"
    );
    assert!(
        !broker.seen().iter().any(|c| c == "place"),
        "no close may be placed after a failed cancel: {:?}",
        broker.seen()
    );
}

/// Without the flag, nothing about the close changed. An unreserved position
/// closes with NO cancel at all -- the pre-#168 behaviour every other caller
/// (web-ui, the MCP server's `json!({})`, an operator's bodyless curl) still
/// gets, byte-identical on the wire.
#[tokio::test]
#[ignore]
async fn a_close_without_the_flag_cancels_nothing() {
    for body in [
        None,
        Some(json!({})),
        Some(json!({ "cancel_resting": false })),
    ] {
        let pool = pool().await;
        seed_btc_position(&pool).await;
        let broker = ClosePathBroker::new(false, false);
        let base = spawn_close_path_broker(broker.clone()).await;

        let (status, resp) = post_close(close_state(pool, base), body.clone()).await;

        assert_eq!(status, StatusCode::ACCEPTED, "body={body:?} resp={resp}");
        let seen = broker.seen();
        assert!(
            !seen.iter().any(|c| c.starts_with("cancel ")),
            "body={body:?} must not cancel: {seen:?}"
        );
        assert!(seen.iter().any(|c| c == "place"), "body={body:?} {seen:?}");
    }
}
