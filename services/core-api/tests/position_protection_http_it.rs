//! Gap #1: `GET /positions/protection` through the real `submit::router`
//! against a stub broker serving the captured positions frame and per-symbol
//! order lists built from the captured order frame. Postgres-gated:
//! `SUBMIT_TEST_URL=... cargo test -p core-api --test position_protection_http_it -- --ignored --test-threads=1`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::RawQuery;
use axum::http::{Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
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
    sqlx::query("TRUNCATE order_submissions, order_rejections, oms_orders, position_adjustments")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

/// The captured TQQQ bracket stop leg, re-pointed at the captured BTC
/// position: live, a sell stop for the whole quantity.
fn btc_stop(status: &str) -> Value {
    let orders: Vec<Value> =
        serde_json::from_str(include_str!("fixtures/alpaca_orders.json")).unwrap();
    let mut o = orders
        .into_iter()
        .find(|o| o["symbol"] == "TQQQ" && o["type"] == "stop")
        .unwrap();
    o["symbol"] = json!("BTC/USD");
    o["asset_class"] = json!("crypto");
    o["qty"] = json!("0.00022948");
    o["status"] = json!(status);
    o
}

#[derive(Default)]
struct Broker {
    positions_reads: AtomicUsize,
    order_queries: Mutex<Vec<String>>,
    /// `None`: answer 500.
    orders: Mutex<Option<Value>>,
}

async fn spawn_broker(b: Arc<Broker>) -> String {
    let (b1, b2) = (b.clone(), b);
    let app = Router::new()
        .route(
            "/v2/positions",
            get(move || {
                let b = b1.clone();
                async move {
                    b.positions_reads.fetch_add(1, Ordering::SeqCst);
                    let v: Value =
                        serde_json::from_str(include_str!("fixtures/alpaca_positions.json"))
                            .unwrap();
                    Json(v)
                }
            }),
        )
        .route(
            "/v2/orders",
            get(move |RawQuery(q): RawQuery| {
                let b = b2.clone();
                async move {
                    b.order_queries.lock().unwrap().push(q.unwrap_or_default());
                    match b.orders.lock().unwrap().clone() {
                        Some(v) => Json(v).into_response(),
                        None => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                    }
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app.into_make_service())
            .await
            .unwrap()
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

/// A bot entry on BTC that asked for a post-fill stop, filled and settled
/// ten minutes ago (outside the arming grace).
async fn bot_obligation(pool: &sqlx::PgPool, retired: bool) {
    sqlx::query(
        "INSERT INTO order_submissions
           (client_order_id, instrument_id, side, request, status, ts_submitted,
            strategy_id, protective_stop_px, protection_retired_at)
         VALUES ('capy-prot-it', 'BTC-USD.X', 1, '{}'::jsonb, 'submitted', 0,
                 'mom-1', 60000, CASE WHEN $1 THEN now() ELSE NULL END)",
    )
    .bind(retired)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO oms_orders (order_id, broker_order_id, instrument_id, side, status, origin,
                                 qty, filled_qty, avg_fill_px, ts_ns, updated_at)
         VALUES ('capy-prot-it', 'b', 'BTC-USD.X', 1, 4, 2, 0.00023, 0.00022948, 64000, 1,
                 now() - interval '10 minutes')",
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn get_protection(st: &SubmitState) -> (StatusCode, Value) {
    let app = router(st.clone());
    let resp = app
        .oneshot(
            Request::get("/positions/protection")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
#[ignore]
async fn a_bot_position_without_its_stop_alarms_and_the_reads_are_shaped_right() {
    let pool = pool().await;
    bot_obligation(&pool, false).await;
    let b = Arc::new(Broker::default());
    *b.orders.lock().unwrap() = Some(json!([]));
    let st = state(pool, spawn_broker(b.clone()).await);

    let (status, json) = get_protection(&st).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    let p = &json["positions"][0];
    assert_eq!(p["instrument_id"], "BTC-USD.X");
    assert_eq!(p["status"], "unprotected");
    assert_eq!(p["alarm"], true, "{json}");
    assert_eq!(p["requested"]["by"], "bot");
    // Positions read twice (orders judged against the second), one order
    // read: status=all for the slashed crypto symbol.
    assert_eq!(b.positions_reads.load(Ordering::SeqCst), 2);
    let q = b.order_queries.lock().unwrap().clone();
    assert_eq!(q.len(), 1, "{q:?}");
    assert!(q[0].contains("status=all"), "{q:?}");
    assert!(
        q[0].contains("BTC%2FUSD") || q[0].contains("BTC/USD"),
        "{q:?}"
    );
}

#[tokio::test]
#[ignore]
async fn a_live_stop_covers_it_and_a_second_read_within_the_ttl_is_cached() {
    let pool = pool().await;
    bot_obligation(&pool, false).await;
    let b = Arc::new(Broker::default());
    *b.orders.lock().unwrap() = Some(json!([btc_stop("held")]));
    let st = state(pool, spawn_broker(b.clone()).await);

    let (_, json) = get_protection(&st).await;
    let p = &json["positions"][0];
    assert_eq!(
        (p["status"].as_str(), p["alarm"].as_bool()),
        (Some("protected"), Some(false)),
        "{json}"
    );
    assert_eq!(p["stops"][0]["stop_price"], "70.5");
    // The router is rebuilt per call in this harness, so each call has its
    // own cache; within one router, the second answer is served from cache.
    let app = router(st.clone());
    for _ in 0..2 {
        let resp = app
            .clone()
            .oneshot(
                Request::get("/positions/protection")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }
    assert_eq!(
        b.positions_reads.load(Ordering::SeqCst),
        4,
        "2 for the first call, 2 for one pass of the cached router"
    );
}

#[tokio::test]
#[ignore]
async fn a_failed_order_read_is_unknown_and_a_retired_request_is_ignored() {
    let pool = pool().await;
    bot_obligation(&pool, true).await;
    let b = Arc::new(Broker::default());
    *b.orders.lock().unwrap() = None;
    let st = state(pool, spawn_broker(b).await);
    let (status, json) = get_protection(&st).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    let p = &json["positions"][0];
    assert_eq!(p["status"], "unknown");
    assert_eq!(p["alarm"], false);
    assert!(p["requested"].is_null(), "retired: no request ({json})");
    assert!(p["reason"].as_str().unwrap().contains("could not be read"));
}

/// A bot entry that never filled is never retired, and asked for nothing on
/// this position: a manual entry's alarm is not the bot's.
#[tokio::test]
#[ignore]
async fn an_entry_that_never_filled_lends_no_strategy_to_the_alarm() {
    let pool = pool().await;
    sqlx::query(
        "INSERT INTO order_submissions
           (client_order_id, instrument_id, side, request, status, ts_submitted,
            strategy_id, protective_stop_px)
         VALUES ('capy-manual-it', 'BTC-USD.X', 1, '{}'::jsonb, 'submitted', 0, NULL, 60000),
                ('capy-never-it', 'BTC-USD.X', 1, '{}'::jsonb, 'submitted', 0, 'mom-2', 60000)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO oms_orders (order_id, broker_order_id, instrument_id, side, status, origin,
                                 qty, filled_qty, avg_fill_px, ts_ns, updated_at)
         VALUES ('capy-manual-it', 'b1', 'BTC-USD.X', 1, 4, 1, 0.00023, 0.00022948, 64000, 1,
                 now() - interval '10 minutes'),
                ('capy-never-it', 'b2', 'BTC-USD.X', 1, 5, 2, 0.001, 0, NULL, 1,
                 now() - interval '30 days')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let b = Arc::new(Broker::default());
    *b.orders.lock().unwrap() = Some(json!([]));
    let st = state(pool, spawn_broker(b).await);
    let (_, json) = get_protection(&st).await;
    let p = &json["positions"][0];
    assert_eq!(p["alarm"], true, "{json}");
    assert_eq!(p["requested"]["by"], "manual", "{json}");
    assert_eq!(p["requested"]["strategy_ids"], json!([]), "{json}");
}

/// The trading screen asks `fresh`: inside the pass interval it gets the
/// last pass marked stale, and no broker read.
#[tokio::test]
#[ignore]
async fn a_fresh_ask_inside_the_interval_is_served_stale_without_a_pass() {
    let pool = pool().await;
    let b = Arc::new(Broker::default());
    *b.orders.lock().unwrap() = Some(json!([]));
    let st = state(pool, spawn_broker(b.clone()).await);
    let app = router(st);
    let mut stale = Vec::new();
    for _ in 0..2 {
        let resp = app
            .clone()
            .oneshot(
                Request::get("/positions/protection?fresh=1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        stale.push(v["stale"].clone());
    }
    assert_eq!(stale, vec![json!(false), json!(true)]);
    assert_eq!(b.positions_reads.load(Ordering::SeqCst), 2, "one pass");
}
