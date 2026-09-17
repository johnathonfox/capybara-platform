//! Postgres-gated test of `GET /orders/working` (#154), driven through the real
//! `submit::router` against a stub broker. Run with a throwaway postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:56154/trading \
//!    cargo test -p core-api --test working_orders_http_it -- --ignored --test-threads=1`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::RawQuery;
use axum::http::{Request, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use core_api::risk::context::RiskLimits;
use core_api::risk::gap_stats::GapStatsCache;
use core_api::risk::shortability::ShortabilityCache;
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

/// A stub Alpaca answering `GET /v2/orders` with `orders`, recording the query
/// it was asked. Nothing here can reach a real broker.
async fn spawn_orders_stub(orders: Value, queries: Arc<Mutex<Vec<String>>>) -> String {
    let app = Router::new().route(
        "/v2/orders",
        get(move |RawQuery(q): RawQuery| {
            let orders = orders.clone();
            let queries = queries.clone();
            async move {
                queries.lock().unwrap().push(q.unwrap_or_default());
                Json(orders)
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
        shortability: Arc::new(ShortabilityCache::new(Duration::from_secs(60))),
        quote_cache: None,
        gap_stats: Arc::new(GapStatsCache::new(
            Duration::from_secs(300),
            100,
            Duration::from_secs(60 * 60 * 24 * 30),
        )),
        marketdata_pool: None,
        overnight_gap_kill_pct: Decimal::from(5),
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

async fn get_working(state: SubmitState, uri: &str) -> (StatusCode, Value) {
    let resp = router(state)
        .oneshot(Request::get(uri).body(Body::empty()).unwrap())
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
          "symbol": "BTC/USD", "qty": "0.0004" },
        // Ours, but no longer live.
        { "client_order_id": own_done, "side": "buy", "status": "canceled",
          "symbol": "BTC/USD" },
        // Another strategy's, a manual order, and a bracket leg the broker
        // minted its own id for.
        { "client_order_id": other, "side": "buy", "status": "new", "symbol": "BTC/USD" },
        { "client_order_id": manual, "side": "sell", "status": "new", "symbol": "AAPL" },
        { "client_order_id": "0b9f3f0e-leg", "side": "sell", "status": "new", "symbol": "AAPL" }
    ]);
    let queries = Arc::new(Mutex::new(Vec::new()));
    let base = spawn_orders_stub(broker_orders, queries.clone()).await;

    let (status, body) = get_working(
        state(pool, base),
        &format!("/orders/working?strategy_id={strategy}"),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!([{
            "instrument_id": "BTC-USD.X",
            "side": "buy",
            "client_order_id": own_entry,
            "status": "new"
        }])
    );
    let asked = queries.lock().unwrap();
    assert_eq!(asked.len(), 1, "one broker read");
    assert!(
        asked[0].contains("status=open"),
        "open orders: {}",
        asked[0]
    );
}

#[tokio::test]
#[ignore]
async fn a_missing_strategy_id_is_refused_without_a_broker_read() {
    let queries = Arc::new(Mutex::new(Vec::new()));
    let base = spawn_orders_stub(json!([]), queries.clone()).await;
    let (status, _) = get_working(state(pool().await, base), "/orders/working?strategy_id=").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(queries.lock().unwrap().is_empty());
}
