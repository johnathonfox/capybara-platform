//! Gap #20 part 1: `GET /risk/overnight-gap/{stats,positions}` through the
//! real `submit::router`, against a stub broker serving the captured account
//! frame and the consolidator's own `instrument_gap_stats` schema.
//! Postgres-gated:
//! `SUBMIT_TEST_URL=... cargo test -p core-api --test gap_check_http_it -- --ignored --test-threads=1`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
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
use serde_json::Value;
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    sqlx::query("TRUNCATE oms_orders, position_adjustments")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

/// The marketdata database, stood in for by its own schema built from the
/// consolidator's migrations, so no other test file sees the table.
async fn md_pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .unwrap();
    sqlx::query("CREATE SCHEMA IF NOT EXISTS gap_check_it")
        .execute(&admin)
        .await
        .unwrap();
    let md = PgPoolOptions::new()
        .after_connect(|conn, _| {
            Box::pin(async move {
                sqlx::query("SET search_path TO gap_check_it")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect(&url)
        .await
        .unwrap();
    for sql in [
        include_str!("../../consolidator/migrations/0002_instrument_gap_stats.sql"),
        include_str!("../../consolidator/migrations/0003_instrument_gap_stats_upside_tail.sql"),
    ] {
        sqlx::raw_sql(sql).execute(&md).await.unwrap();
    }
    // `md_bars_1m` stood in for with the columns the price read uses (the
    // real one is a TimescaleDB hypertable).
    // Recreated every run, so an older stand-in's columns never linger; the
    // search path holds only this schema.
    sqlx::query("DROP TABLE IF EXISTS md_bars_1m")
        .execute(&md)
        .await
        .unwrap();
    sqlx::query(
        "CREATE TABLE md_bars_1m (
            ts_open timestamptz NOT NULL, instrument_id text NOT NULL,
            close numeric NOT NULL, ts_open_ns bigint NOT NULL)",
    )
    .execute(&md)
    .await
    .unwrap();
    sqlx::query("TRUNCATE instrument_gap_stats, md_bars_1m")
        .execute(&md)
        .await
        .unwrap();
    md
}

async fn bar(md: &sqlx::PgPool, id: &str, close: &str, age: &str) {
    sqlx::query(
        "INSERT INTO md_bars_1m (ts_open, instrument_id, close, ts_open_ns)
         VALUES (now() - $3::interval, $1, $2::numeric,
                 (EXTRACT(EPOCH FROM now() - $3::interval) * 1e9)::bigint)",
    )
    .bind(id)
    .bind(close)
    .bind(age)
    .execute(md)
    .await
    .unwrap();
}

/// `/v2/account` from the captured frame; `fail` answers 500.
async fn spawn_broker(hits: Arc<AtomicUsize>, fail: bool) -> String {
    let app = Router::new().route(
        "/v2/account",
        get(move || {
            let hits = hits.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                if fail {
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
                let v: Value =
                    serde_json::from_str(include_str!("fixtures/alpaca_account.json")).unwrap();
                Json(v).into_response()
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

fn state(pool: sqlx::PgPool, base: String, marketdata: Option<sqlx::PgPool>) -> SubmitState {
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
        marketdata_pool: marketdata,
        overnight_gap_kill_pct: Decimal::from(5),
        open_orders: Arc::new(core_api::submit::open_orders_cache::OpenOrdersCache::new(
            Duration::from_secs(60),
        )),
    }
}

async fn gap_row(pool: &sqlx::PgPool, id: &str, samples: i32, age: &str) {
    sqlx::query(
        "INSERT INTO instrument_gap_stats
           (instrument_id, sample_count, window_start_ns, window_end_ns,
            p1_gap_pct, p5_gap_pct, p50_gap_pct, p99_gap_pct, computed_at)
         VALUES ($1, $2, 1, 2, -14.44, -6.1, 0.2, 11.2, now() - $3::interval)",
    )
    .bind(id)
    .bind(samples)
    .bind(age)
    .execute(pool)
    .await
    .unwrap();
}

async fn get_json(st: &SubmitState, path: &str) -> (StatusCode, Value) {
    let resp = router(st.clone())
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

fn instrument<'a>(v: &'a Value, id: &str) -> &'a Value {
    v["instruments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["instrument_id"] == id)
        .unwrap_or_else(|| panic!("{id} missing: {v}"))
}

#[tokio::test]
#[ignore]
async fn stats_classify_every_registry_equity_by_the_gates_rules() {
    let pool = pool().await;
    let md = md_pool().await;
    gap_row(&md, "SOXL.US", 500, "1 day").await;
    gap_row(&md, "AAPL.US", 500, "40 days").await;
    gap_row(&md, "SPY.US", 10, "1 day").await;
    let hits = Arc::new(AtomicUsize::new(0));
    let st = state(pool, spawn_broker(hits.clone(), false).await, Some(md));

    let (status, v) = get_json(&st, "/risk/overnight-gap/stats").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["marketdata"], "connected");
    assert_eq!(instrument(&v, "SOXL.US")["stat"]["status"], "known");
    let aapl = instrument(&v, "AAPL.US");
    assert_eq!(aapl["stat"]["unknown_reason"], "stale");
    assert_eq!(aapl["row"]["p1_pct"], "-14.44", "stale keeps its row: {v}");
    assert_eq!(
        instrument(&v, "SPY.US")["stat"]["unknown_reason"],
        "too_few_samples"
    );
    assert_eq!(v["summary"]["known"], 1);
    assert_eq!(v["summary"]["stale"], 1);
    assert_eq!(v["summary"]["too_few_samples"], 1);
    assert!(v["summary"]["no_row"].as_u64().unwrap() >= 1, "{v}");
    assert!(
        v["instruments"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| !i["instrument_id"].as_str().unwrap().ends_with(".X")),
        "crypto is not listed"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0, "no broker call");

    // No marketdata pool: said so, never a healthy empty answer.
    let st = state(st.pool.clone(), "http://127.0.0.1:9".into(), None);
    let (_, v) = get_json(&st, "/risk/overnight-gap/stats").await;
    assert_eq!(v["marketdata"], "unavailable");
}

async fn hold(pool: &sqlx::PgPool, id: &str, qty: &str) {
    sqlx::query(
        "INSERT INTO oms_orders (order_id, broker_order_id, instrument_id, side, status, origin,
                                 qty, filled_qty, avg_fill_px, ts_ns)
         VALUES ($1, $1, $2, 1, 4, 1, $3::numeric, $3::numeric, 100, 1)",
    )
    .bind(format!("gap-it-{id}"))
    .bind(id)
    .bind(qty)
    .execute(pool)
    .await
    .unwrap();
}

fn position<'a>(v: &'a Value, id: &str) -> &'a Value {
    v["positions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["instrument_id"] == id)
        .unwrap_or_else(|| panic!("{id} missing: {v}"))
}

/// No two-sided quote and no recent bar: no price, so no verdict, and no
/// account read is spent on it.
#[tokio::test]
#[ignore]
async fn a_position_with_no_price_is_unknown_and_costs_no_account_read() {
    let pool = pool().await;
    let md = md_pool().await;
    gap_row(&md, "SOXL.US", 500, "1 day").await;
    bar(&md, "SOXL.US", "106", "30 days").await; // too old to price
    hold(&pool, "SOXL.US", "10").await;
    hold(&pool, "BTC-USD.X", "0.001").await;
    let before: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM order_submissions), (SELECT count(*) FROM order_rejections)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let st = state(
        pool.clone(),
        spawn_broker(hits.clone(), false).await,
        Some(md.clone()),
    );
    let (status, v) = get_json(&st, "/risk/overnight-gap/positions").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["account_wide"], true);
    let soxl = position(&v, "SOXL.US");
    assert_eq!(soxl["stat"]["status"], "known");
    assert_eq!(soxl["verdict"]["unknown_reason"], "no_price", "{v}");
    assert_eq!(
        position(&v, "BTC-USD.X")["verdict"]["verdict"],
        "not_applicable"
    );
    assert!(v["total_worst_case"].is_null(), "nothing priced: {v}");
    assert_eq!(v["rows_excluded_from_total"], 1);
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "no account read for nothing"
    );

    // A bar inside the read's reach but behind several regular sessions
    // (six days always spans at least four) is out of date: shown with its
    // age, never priced into a verdict or the total.
    bar(&md, "SOXL.US", "106", "6 days").await;
    let (_, v) = get_json(&st, "/risk/overnight-gap/positions").await;
    let soxl = position(&v, "SOXL.US");
    assert_eq!(soxl["verdict"]["unknown_reason"], "stale_price", "{v}");
    assert_eq!(soxl["price_source"], "last_1m_bar");
    assert_eq!(soxl["price"], "106");
    assert!(
        soxl["price_age_secs"].as_i64().unwrap() >= 6 * 86_400 - 60,
        "{v}"
    );
    assert!(
        v["total_worst_case"].is_null(),
        "a stale price is no total: {v}"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0, "no account read for it");
    let after: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM order_submissions), (SELECT count(*) FROM order_rejections)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(before, after, "a read writes nothing");
}

/// The equity price that exists: the newest stored 1m close. One account
/// read prices the verdict; a failed one says so and keeps the statistics.
#[tokio::test]
#[ignore]
async fn a_position_is_priced_from_its_last_bar_with_one_account_read() {
    let pool = pool().await;
    let md = md_pool().await;
    gap_row(&md, "SOXL.US", 500, "1 day").await;
    bar(&md, "SOXL.US", "100", "2 hours").await;
    bar(&md, "SOXL.US", "106", "5 minutes").await;
    hold(&pool, "SOXL.US", "10").await;
    let hits = Arc::new(AtomicUsize::new(0));
    let st = state(
        pool.clone(),
        spawn_broker(hits.clone(), false).await,
        Some(md.clone()),
    );
    let (_, v) = get_json(&st, "/risk/overnight-gap/positions").await;
    let soxl = position(&v, "SOXL.US");
    assert_eq!(soxl["price"], "106", "the newest close: {v}");
    assert_eq!(soxl["price_source"], "last_1m_bar");
    assert!(
        v["as_of_ns"].as_i64().is_some_and(|t| t > 0),
        "ages are stamped: {v}"
    );
    assert_eq!(soxl["verdict"]["verdict"], "within_budget", "{v}");
    // 10 x 106 x 14.44% = 153.06; budget 5% of 32333.48 = 1616.67.
    assert_eq!(soxl["verdict"]["worst_case"], "153.06");
    assert_eq!(soxl["verdict"]["budget"], "1616.67");
    assert_eq!(v["total_worst_case"], "153.06");
    assert_eq!(hits.load(Ordering::SeqCst), 1, "one account read");

    let st = state(
        pool.clone(),
        spawn_broker(Arc::default(), true).await,
        Some(md),
    );
    let (status, v) = get_json(&st, "/risk/overnight-gap/positions").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let soxl = position(&v, "SOXL.US");
    assert_eq!(soxl["stat"]["status"], "known");
    assert_eq!(soxl["verdict"]["unknown_reason"], "account_unavailable");
}

#[tokio::test]
#[ignore]
async fn a_flat_book_is_an_empty_list() {
    let pool = pool().await;
    let hits = Arc::new(AtomicUsize::new(0));
    let md = md_pool().await;
    let st = state(pool, spawn_broker(hits.clone(), false).await, Some(md));
    let (status, v) = get_json(&st, "/risk/overnight-gap/positions").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["positions"], serde_json::json!([]));
    assert_eq!(hits.load(Ordering::SeqCst), 0, "nothing to judge, no call");
}
