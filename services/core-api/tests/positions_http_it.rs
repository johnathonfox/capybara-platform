//! Postgres-gated test of `GET /positions` (gap #25) through the real submit
//! router, against a stub Alpaca serving the CAPTURED positions frame
//! byte for byte.
//!
//! ```text
//! SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!   cargo test -p core-api --test positions_http_it -- --ignored --test-threads=1
//! ```

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::Router;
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

/// A stub Alpaca answering `GET /v2/positions` with the captured file's
/// bytes, or a 500.
async fn spawn_broker(ok: bool) -> String {
    let app = Router::new().route(
        "/v2/positions",
        get(move || async move {
            if ok {
                (
                    [(header::CONTENT_TYPE, "application/json")],
                    include_str!("fixtures/alpaca_positions.json"),
                )
                    .into_response()
            } else {
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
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

async fn get_positions(state: SubmitState) -> (StatusCode, Value) {
    let (status, _, body) = get_positions_with_header(state).await;
    (status, body)
}

async fn get_positions_with_header(state: SubmitState) -> (StatusCode, Option<String>, Value) {
    let resp = router(state)
        .oneshot(Request::get("/positions").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let unmapped = resp
        .headers()
        .get("x-positions-unmapped")
        .map(|v| v.to_str().unwrap().to_string());
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        unmapped,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
#[ignore]
async fn positions_carry_the_brokers_valuation_from_the_captured_frame() {
    let pool = pool().await;
    let base = spawn_broker(true).await;
    let (status, unmapped, body) = get_positions_with_header(state(pool, base)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        unmapped.as_deref(),
        Some(""),
        "every captured position mapped, and the header says so"
    );
    assert_eq!(
        body,
        serde_json::json!([{
            "instrument_id": "BTC-USD.X",
            "qty": "0.00022948",
            "avg_price": "63906.79",
            "side": "long",
            "market_value": "14.672674",
            "cost_basis": "14.66533",
            "unrealized_pl": "0.007344",
            "unrealized_plpc": "0.0005",
            "current_price": "63938.79"
        }])
    );
}

#[tokio::test]
#[ignore]
async fn a_broker_failure_is_a_502_not_an_empty_book() {
    let pool = pool().await;
    let base = spawn_broker(false).await;
    let (status, _) = get_positions(state(pool, base)).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
}
