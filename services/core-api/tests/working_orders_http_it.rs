//! Postgres-gated tests of `GET /orders/working` and `POST
//! /orders/working/cancel` (#154), driven through the real `submit::router`
//! against a stub broker. Run with a throwaway postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:56154/trading \
//!    cargo test -p core-api --test working_orders_http_it -- --ignored --test-threads=1`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path, RawQuery};
use axum::http::{Request, StatusCode};
use axum::routing::{delete, get};
use axum::{Json, Router};
use core_api::risk::asset::AssetCache;
use core_api::risk::context::RiskLimits;
use core_api::risk::gap_stats::GapStatsCache;
use core_api::submit::alpaca::TradingClient;
use core_api::submit::{router, SubmitState};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    pool
}

/// CI runs every core-api integration test against one shared database, so
/// this test's rows carry ids no other run or test can hold, rather than
/// clearing a table other tests write to.
fn unique(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}-{nanos}")
}

/// What the stub broker saw.
#[derive(Default)]
struct Seen {
    open_order_queries: Vec<String>,
    lookups: Vec<String>,
    cancels: Vec<String>,
}

/// A captured Alpaca order (the same fixture `submit_http_it` uses), live, under
/// `client_order_id`.
fn live_order(client_order_id: &str) -> Value {
    let orders: Vec<Value> =
        serde_json::from_str(include_str!("fixtures/alpaca_orders.json")).unwrap();
    let mut o = orders[0].clone();
    o["client_order_id"] = json!(client_order_id);
    o["id"] = json!(format!("broker-{client_order_id}"));
    o["status"] = json!("new");
    o
}

/// A stub Alpaca: `GET /v2/orders` answers `open`, the by-client-id lookup
/// answers a live order, `DELETE /v2/orders/{id}` succeeds. Records every call.
/// Nothing here can reach a real broker.
async fn spawn_broker(open: Value, seen: Arc<Mutex<Seen>>) -> String {
    let (s1, s2, s3) = (seen.clone(), seen.clone(), seen);
    let app = Router::new()
        .route(
            "/v2/orders",
            get(move |RawQuery(q): RawQuery| {
                let open = open.clone();
                let seen = s1.clone();
                async move {
                    seen.lock()
                        .unwrap()
                        .open_order_queries
                        .push(q.unwrap_or_default());
                    Json(open)
                }
            }),
        )
        .route(
            "/v2/orders:by_client_order_id",
            get(move |RawQuery(q): RawQuery| {
                let seen = s2.clone();
                async move {
                    let q = q.unwrap_or_default();
                    let id = q
                        .split('&')
                        .find_map(|kv| kv.strip_prefix("client_order_id="))
                        .unwrap_or_default()
                        .to_string();
                    seen.lock().unwrap().lookups.push(id.clone());
                    Json(live_order(&id))
                }
            }),
        )
        .route(
            "/v2/orders/{id}",
            delete(move |Path(id): Path<String>| {
                let seen = s3.clone();
                async move {
                    seen.lock().unwrap().cancels.push(id);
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

fn state(pool: sqlx::PgPool, base: String) -> SubmitState {
    SubmitState {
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
    }
}

async fn submitted(
    pool: &sqlx::PgPool,
    client_order_id: &str,
    instrument: &str,
    strategy: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO order_submissions
           (client_order_id, instrument_id, side, request, status, ts_submitted, strategy_id)
         VALUES ($1, $2, 1, '{}'::jsonb, 'submitted', 0, $3)",
    )
    .bind(client_order_id)
    .bind(instrument)
    .bind(strategy)
    .execute(pool)
    .await
    .unwrap();
}

async fn call(st: &SubmitState, req: Request<Body>) -> (StatusCode, Value) {
    let resp = router(st.clone()).oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn get_working(strategy: &str) -> Request<Body> {
    Request::get(format!("/orders/working?strategy_id={strategy}"))
        .body(Body::empty())
        .unwrap()
}

fn post_cancel(strategy: &str, client_order_id: &str) -> Request<Body> {
    Request::post("/orders/working/cancel")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({ "strategy_id": strategy, "client_order_id": client_order_id }).to_string(),
        ))
        .unwrap()
}

/// #154. Only this strategy's own orders that the broker still lists as live
/// come back, keyed to the registry instrument they were submitted for.
#[tokio::test]
#[ignore]
async fn lists_only_this_strategys_live_orders_at_the_broker() {
    let pool = pool().await;
    let strategy = unique("rsi-154");
    let own_entry = unique("capy-own-entry");
    let own_done = unique("capy-own-done");
    let other = unique("capy-other");
    let manual = unique("capy-manual");
    submitted(&pool, &own_entry, "BTC-USD.X", Some(&strategy)).await;
    submitted(&pool, &own_done, "BTC-USD.X", Some(&strategy)).await;
    submitted(&pool, &other, "BTC-USD.X", Some("someone-else")).await;
    submitted(&pool, &manual, "AAPL.US", None).await;

    let broker_orders = json!([
        // Ours, still resting: the entry in flight.
        { "client_order_id": own_entry, "side": "buy", "status": "new",
          "symbol": "BTC/USD", "qty": "0.0004",
          "created_at": "2026-09-17T04:12:51.4Z", "submitted_at": "2026-09-17T04:12:51.429837Z" },
        // Ours, but no longer live.
        { "client_order_id": own_done, "side": "buy", "status": "canceled",
          "symbol": "BTC/USD" },
        // Another strategy's, a manual order, and a bracket leg the broker
        // minted its own id for.
        { "client_order_id": other, "side": "buy", "status": "new", "symbol": "BTC/USD" },
        { "client_order_id": manual, "side": "sell", "status": "new", "symbol": "AAPL" },
        { "client_order_id": "0b9f3f0e-leg", "side": "sell", "status": "new", "symbol": "AAPL" }
    ]);
    let seen = Arc::new(Mutex::new(Seen::default()));
    let st = state(pool, spawn_broker(broker_orders, seen.clone()).await);

    let (status, body) = call(&st, get_working(&strategy)).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!([{
            "instrument_id": "BTC-USD.X",
            "side": "buy",
            "client_order_id": own_entry,
            "status": "new",
            "submitted_ns": 1_789_618_371_429_837_000i64
        }])
    );
    let seen = seen.lock().unwrap();
    assert_eq!(seen.open_order_queries.len(), 1, "one broker read");
    assert!(
        seen.open_order_queries[0].contains("status=open"),
        "open orders: {}",
        seen.open_order_queries[0]
    );
}

/// #154 review: every bot reads on the same bar close. Within the TTL they
/// share one broker read; a cancel (as any placement) invalidates it, so the
/// next read is fresh rather than a list that predates the change.
#[tokio::test]
#[ignore]
async fn callers_share_one_broker_read_until_an_order_changes() {
    let pool = pool().await;
    let strategy = unique("rsi-154-cache");
    let entry = unique("capy-cache-entry");
    submitted(&pool, &entry, "BTC-USD.X", Some(&strategy)).await;
    let open = json!([{ "client_order_id": entry, "side": "buy", "status": "new",
                        "submitted_at": "2026-09-17T04:12:51Z" }]);
    let seen = Arc::new(Mutex::new(Seen::default()));
    let st = state(pool, spawn_broker(open, seen.clone()).await);

    for _ in 0..3 {
        assert_eq!(call(&st, get_working(&strategy)).await.0, StatusCode::OK);
        assert_eq!(
            call(&st, get_working("another-bot")).await.0,
            StatusCode::OK
        );
    }
    assert_eq!(
        seen.lock().unwrap().open_order_queries.len(),
        1,
        "six callers, one read"
    );

    assert_eq!(
        call(&st, post_cancel(&strategy, &entry)).await.0,
        StatusCode::OK
    );
    assert_eq!(call(&st, get_working(&strategy)).await.0, StatusCode::OK);
    assert_eq!(
        seen.lock().unwrap().open_order_queries.len(),
        2,
        "the cancel invalidated the cached list"
    );
}

/// #154 review: a stale entry is cancelled by id -- and only an id this
/// strategy placed. Another strategy's order is refused before any broker call.
#[tokio::test]
#[ignore]
async fn cancels_only_an_order_this_strategy_placed() {
    let pool = pool().await;
    let strategy = unique("rsi-154-cancel");
    let mine = unique("capy-mine");
    let theirs = unique("capy-theirs");
    submitted(&pool, &mine, "BTC-USD.X", Some(&strategy)).await;
    submitted(&pool, &theirs, "BTC-USD.X", Some("someone-else")).await;
    let seen = Arc::new(Mutex::new(Seen::default()));
    let st = state(pool, spawn_broker(json!([]), seen.clone()).await);

    let (status, _) = call(&st, post_cancel(&strategy, &theirs)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(
        seen.lock().unwrap().lookups.is_empty(),
        "refused before the broker"
    );
    assert!(seen.lock().unwrap().cancels.is_empty());

    let (status, body) = call(&st, post_cancel(&strategy, &mine)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "canceled": format!("broker-{mine}") }));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.lookups, vec![mine.clone()]);
    assert_eq!(seen.cancels, vec![format!("broker-{mine}")]);
}

#[tokio::test]
#[ignore]
async fn a_missing_strategy_id_is_refused_without_a_broker_read() {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let st = state(pool().await, spawn_broker(json!([]), seen.clone()).await);
    let (status, _) = call(&st, get_working("")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(seen.lock().unwrap().open_order_queries.is_empty());
}
