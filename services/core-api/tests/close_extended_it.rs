//! Postgres-gated tests of `POST /positions/{id}/close` outside the regular
//! session: an extended-hours close is a limit through the touch, and one that
//! cannot be priced is refused with nothing touched (operator choice
//! 2026-10-12: "we don't really want market orders"). Overnight, with no
//! session to trade in, the close is still a market order for the open.
//!
//! Run with a throwaway postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test close_extended_it -- --ignored --test-threads=1`.
//!
//! The stub broker serves captured frames only: the AAPL SIP and IEX quotes
//! (`tests/fixtures/MARKET_DATA_PROVENANCE.md`, re-stamped to now and nothing
//! else), the captured AAPL long and the captured order.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{Method, StatusCode};
use axum::response::IntoResponse;
use axum::Router;
use core_api::auth::session::AuthedUser;
use core_api::risk::asset::AssetCache;
use core_api::risk::context::RiskLimits;
use core_api::risk::gap_stats::GapStatsCache;
use core_api::submit::alpaca::TradingClient;
use core_api::submit::{router, SubmitState};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

const SIP: &str = include_str!("fixtures/alpaca_latest_quote_aapl_sip.json");
const IEX: &str = include_str!("fixtures/alpaca_latest_quote_aapl_iex.json");

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    pool
}

/// A one-share AAPL long in the ledger, the size of the captured position.
/// Idempotent: the pool is migrated, not truncated.
async fn seed_aapl_long(pool: &sqlx::PgPool) {
    sqlx::query("DELETE FROM oms_orders WHERE instrument_id = 'AAPL.US'")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO oms_orders (order_id, broker_order_id, instrument_id, side, status, origin, qty, filled_qty, ts_ns)
         VALUES ('entry-close-ext','b-close-ext','AAPL.US',1,4,1,'1','1'::numeric,0)")
        .execute(pool)
        .await
        .unwrap();
}

/// A captured quote frame with its timestamp moved to now, so the order path's
/// freshness gate reads it as current. The only edit.
fn restamped(frame: &str) -> String {
    let t = frame
        .split("\"t\":\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("a quote timestamp");
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
    frame.replace(t, &now)
}

fn captured_order(client_order_id: &str) -> Value {
    let orders: Vec<Value> =
        serde_json::from_str(include_str!("fixtures/alpaca_orders.json")).unwrap();
    let mut o = orders[0].clone();
    o["client_order_id"] = json!(client_order_id);
    o["id"] = json!(format!("broker-{client_order_id}"));
    o
}

/// What the broker serves, and what it saw.
struct Broker {
    /// `None` answers the quote read with a 500.
    quote: Option<&'static str>,
    /// The `/v3/clock` phase: `pre`, `core`, `post` or `closed`.
    phase: &'static str,
    calls: Mutex<Vec<String>>,
    placed: Mutex<Vec<Value>>,
}

impl Broker {
    fn seen(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
    fn count(&self, what: &str) -> usize {
        self.seen().iter().filter(|c| c.as_str() == what).count()
    }
}

async fn spawn_broker(quote: Option<&'static str>, phase: &'static str) -> (Arc<Broker>, String) {
    let broker = Arc::new(Broker {
        quote,
        phase,
        calls: Mutex::new(Vec::new()),
        placed: Mutex::new(Vec::new()),
    });
    let b = broker.clone();
    let app = Router::new().fallback(move |req: Request| {
        let b = b.clone();
        async move {
            let path = req.uri().path().to_string();
            let method = req.method().clone();
            let now = chrono::Utc::now();
            let later = (now + chrono::Duration::hours(1)).to_rfc3339();
            if method == Method::GET && path == "/v2/stocks/quotes/latest" {
                b.calls.lock().unwrap().push("quote".into());
                return match b.quote {
                    Some(frame) => (
                        [(axum::http::header::CONTENT_TYPE, "application/json")],
                        restamped(frame),
                    )
                        .into_response(),
                    None => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                };
            }
            if method == Method::GET && path == "/v3/clock" {
                return axum::Json(json!({"clocks": [{
                    "market": {"acronym": "NYSE", "name": "New York Stock Exchange",
                               "timezone": "America/New_York", "mic": "XNYS", "bic": null},
                    "timestamp": now.to_rfc3339(), "is_market_day": true,
                    "next_market_open": later, "next_market_close": later,
                    "phase": b.phase, "phase_until": later
                }]}))
                .into_response();
            }
            if method == Method::GET && path == "/v2/clock" {
                return axum::Json(json!({
                    "timestamp": now.to_rfc3339(), "is_open": b.phase == "core",
                    "next_open": later, "next_close": later
                }))
                .into_response();
            }
            if method == Method::GET && path == "/v2/positions/AAPL" {
                b.calls.lock().unwrap().push("position".into());
                let positions: Vec<Value> =
                    serde_json::from_str(include_str!("fixtures/alpaca_positions_aapl_long.json"))
                        .unwrap();
                return axum::Json(positions[0].clone()).into_response();
            }
            if method == Method::GET && path == "/v2/orders" {
                b.calls.lock().unwrap().push("list_orders".into());
                return axum::Json(json!([])).into_response();
            }
            if method == Method::POST && path == "/v2/orders" {
                b.calls.lock().unwrap().push("place".into());
                let bytes = axum::body::to_bytes(req.into_body(), usize::MAX)
                    .await
                    .unwrap();
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                let coid = body["client_order_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                b.placed.lock().unwrap().push(body);
                return axum::Json(captured_order(&coid)).into_response();
            }
            b.calls
                .lock()
                .unwrap()
                .push(format!("unhandled {method} {path}"));
            StatusCode::NOT_FOUND.into_response()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app.into_make_service())
            .await
            .unwrap();
    });
    (broker, format!("http://{addr}"))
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
        producer: Arc::new(bus::Producer::connect("localhost:9092").unwrap()),
        registry: Arc::new(contracts::registry::Registry::load_default().unwrap()),
        limits: RiskLimits {
            max_notional: Decimal::from(25_000),
            max_qty: None,
        },
        max_quote_age_ns: 30_000_000_000,
        assets: Arc::new(AssetCache::new(Duration::from_secs(60))),
        dynamic_equities: false,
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

/// The operator's Close, as the positions panel sends it.
async fn close_as_operator(st: SubmitState) -> (StatusCode, Value) {
    let coid = core_api::submit::order::new_client_order_id();
    let mut req = Request::post("/positions/AAPL.US/close")
        .header("content-type", "application/json")
        .body(Body::from(json!({ "client_order_id": coid }).to_string()))
        .unwrap();
    req.extensions_mut().insert(AuthedUser {
        username: "operator".into(),
        role: "operator".into(),
        csrf_token: String::new(),
    });
    let resp = router(st).oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn violation(body: &Value) -> (&str, &str) {
    let v = &body["violations"][0];
    (
        v["code"].as_str().unwrap_or_default(),
        v["message"].as_str().unwrap_or_default(),
    )
}

/// After hours with no quote at all: the read fails (the SDK has already
/// retried it), and the close is refused before the position is read, so no
/// pre-close cancel can run and nothing is sent. It used to queue a market
/// order for the next open.
#[tokio::test]
#[ignore]
async fn a_failed_quote_read_refuses_the_close_with_nothing_touched() {
    let pool = pool().await;
    seed_aapl_long(&pool).await;
    let (broker, base) = spawn_broker(None, "post").await;

    let (status, body) = close_as_operator(state(pool, base)).await;

    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "body: {body}");
    let (code, message) = violation(&body);
    assert_eq!(code, "close_unpriced");
    assert!(message.contains("no quote could be read"), "{message}");
    assert!(message.contains("Nothing was sent"), "{message}");
    let seen = broker.seen();
    assert!(
        broker.count("quote") >= 2,
        "the failed read is retried (by the SDK): {seen:?}"
    );
    assert!(
        seen.iter().all(|c| c == "quote"),
        "no position read, no cancel, no order: {seen:?}"
    );
}

/// After hours on the captured IEX frame (`0.01` bid): not a market (`F-31`),
/// so the close is refused, and the stub is not re-read.
#[tokio::test]
#[ignore]
async fn a_stub_quote_refuses_the_close_without_a_retry() {
    let pool = pool().await;
    seed_aapl_long(&pool).await;
    let (broker, base) = spawn_broker(Some(IEX), "post").await;

    let (status, body) = close_as_operator(state(pool, base)).await;

    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "body: {body}");
    let (code, message) = violation(&body);
    assert_eq!(code, "close_unpriced");
    assert!(message.contains("not a market"), "{message}");
    assert_eq!(broker.seen(), vec!["quote"], "one read, nothing else");
}

/// The control: after hours on the captured SIP frame (336.02 / 336.09) the
/// close goes out as an extended-hours limit 15 bps under the bid.
#[tokio::test]
#[ignore]
async fn a_real_quote_closes_at_an_extended_limit() {
    let pool = pool().await;
    seed_aapl_long(&pool).await;
    let (broker, base) = spawn_broker(Some(SIP), "post").await;

    let (status, body) = close_as_operator(state(pool, base)).await;

    assert_eq!(status, StatusCode::ACCEPTED, "body: {body}");
    let placed = broker.placed.lock().unwrap().clone();
    assert_eq!(placed.len(), 1, "calls: {:?}", broker.seen());
    let order = &placed[0];
    assert_eq!(order["side"], "sell");
    assert_eq!(order["type"], "limit");
    assert_eq!(order["extended_hours"], true);
    // 336.02 x (1 - 0.0015) = 335.51597, rounded to the cent.
    assert_eq!(order["limit_price"], "335.52");
    assert_eq!(order["qty"], "1");
}

/// Overnight there is no session to trade in, so nothing is priced and the
/// close stays a market order for the open (operator choice 2026-10-12 left
/// this as it was).
#[tokio::test]
#[ignore]
async fn overnight_the_close_is_still_a_market_order_for_the_open() {
    let pool = pool().await;
    seed_aapl_long(&pool).await;
    let (broker, base) = spawn_broker(Some(SIP), "closed").await;

    let (status, body) = close_as_operator(state(pool, base)).await;

    assert_eq!(status, StatusCode::ACCEPTED, "body: {body}");
    let placed = broker.placed.lock().unwrap().clone();
    assert_eq!(placed.len(), 1, "calls: {:?}", broker.seen());
    assert_eq!(placed[0]["type"], "market");
    assert!(
        !placed[0]["extended_hours"].as_bool().unwrap_or(false),
        "a market order is never extended-hours: {}",
        placed[0]
    );
}
