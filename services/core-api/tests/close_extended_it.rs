//! Postgres-gated tests of `POST /positions/{id}/close` outside the regular
//! session: an extended-hours close is a limit through the touch, and an
//! operator's that cannot be priced is refused with nothing touched (operator
//! choice 2026-10-12: "we don't really want market orders"), while a service
//! principal's queues a market order for the open as before. Overnight, with
//! no session to trade in, the close is still a market order for the open. A
//! same-key retry is answered from its row before any of that, and a close
//! that cancelled first reads its price again.
//!
//! Run with a throwaway postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test close_extended_it -- --ignored --test-threads=1`.
//!
//! The stub broker serves captured frames only: the AAPL SIP and IEX quotes
//! (`tests/fixtures/MARKET_DATA_PROVENANCE.md`, re-stamped to now and nothing
//! else), the captured AAPL long (its `qty_available` set to 0 while a stop
//! reserves it), the captured order, and the captured AAPL sell stop as the
//! resting order.

use std::sync::atomic::{AtomicBool, Ordering};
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

/// The captured AAPL sell stop, re-keyed to rest (`status: new`): the order
/// that reserves the share while it is listed.
fn captured_resting_stop() -> Value {
    let orders: Vec<Value> =
        serde_json::from_str(include_str!("fixtures/alpaca_orders.json")).unwrap();
    let mut o = orders
        .into_iter()
        .find(|o| o["symbol"] == "AAPL" && o["order_type"] == "stop" && o["side"] == "sell")
        .expect("a captured AAPL sell stop");
    o["status"] = json!("new");
    o
}

/// What the broker serves, and what it saw.
struct Broker {
    /// The quote frame served; `None` answers the read with a 500. A test may
    /// switch it between requests.
    quote: Mutex<Option<&'static str>>,
    /// Serve the frame with its captured timestamp, days old, instead of
    /// re-stamping it to now (`F-34`).
    as_captured: AtomicBool,
    /// The frame served from the first cancel on, for a close that reads its
    /// price again after a pre-close cancel. `None` leaves `quote` as it is.
    quote_after_cancel: Option<&'static str>,
    /// The `/v3/clock` phase: `pre`, `core`, `post` or `closed`.
    phase: &'static str,
    /// Whether a resting stop reserves the share: the position reads
    /// `qty_available` 0 and the stop is listed, until it is cancelled.
    reserved: AtomicBool,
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

/// A broker serving `quote` in `phase`, with nothing reserved.
fn broker(quote: Option<&'static str>, phase: &'static str) -> Broker {
    Broker {
        quote: Mutex::new(quote),
        as_captured: AtomicBool::new(false),
        quote_after_cancel: None,
        phase,
        reserved: AtomicBool::new(false),
        calls: Mutex::new(Vec::new()),
        placed: Mutex::new(Vec::new()),
    }
}

async fn spawn_broker(quote: Option<&'static str>, phase: &'static str) -> (Arc<Broker>, String) {
    serve(broker(quote, phase)).await
}

async fn serve(broker: Broker) -> (Arc<Broker>, String) {
    let broker = Arc::new(broker);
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
                let quote = *b.quote.lock().unwrap();
                return match quote {
                    Some(frame) => (
                        [(axum::http::header::CONTENT_TYPE, "application/json")],
                        if b.as_captured.load(Ordering::SeqCst) {
                            frame.to_string()
                        } else {
                            restamped(frame)
                        },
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
                let mut position = positions[0].clone();
                if b.reserved.load(Ordering::SeqCst) {
                    position["qty_available"] = json!("0");
                }
                return axum::Json(position).into_response();
            }
            if method == Method::GET && path == "/v2/orders" {
                b.calls.lock().unwrap().push("list_orders".into());
                let resting = if b.reserved.load(Ordering::SeqCst) {
                    vec![captured_resting_stop()]
                } else {
                    vec![]
                };
                return axum::Json(resting).into_response();
            }
            if method == Method::DELETE && path.starts_with("/v2/orders/") {
                let id = path.trim_start_matches("/v2/orders/");
                b.calls.lock().unwrap().push(format!("cancel {id}"));
                // The cancel releases the reservation, as it does live.
                b.reserved.store(false, Ordering::SeqCst);
                if let Some(frame) = b.quote_after_cancel {
                    *b.quote.lock().unwrap() = Some(frame);
                }
                return StatusCode::NO_CONTENT.into_response();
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

/// The operator's Close, as the positions panel sends it.
async fn close_as_operator(st: SubmitState) -> (StatusCode, Value) {
    let coid = core_api::submit::order::new_client_order_id();
    close_as(st, "operator", &coid).await
}

/// A close by a principal of `role` under the key `client_order_id`.
async fn close_as(st: SubmitState, role: &str, client_order_id: &str) -> (StatusCode, Value) {
    let mut req = Request::post("/positions/AAPL.US/close")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({ "client_order_id": client_order_id }).to_string(),
        ))
        .unwrap();
    req.extensions_mut().insert(AuthedUser {
        username: role.into(),
        role: role.into(),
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

    let (status, body) = close_as_operator(state(pool.clone(), base)).await;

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
    // F-34: recorded too, under the key the close was sent with.
    let key = body["client_order_id"].as_str().expect("the refusal's key");
    assert!(
        rejection_for(&pool, key).await.is_some(),
        "listed among the rejections"
    );
    assert!(
        seen.iter().all(|c| c == "quote"),
        "no position read, no cancel, no order: {seen:?}"
    );
}

/// The rejection row an unpriced close leaves (`F-34`), read the way the
/// blotter's Rejected tab reads it.
async fn rejection_for(pool: &sqlx::PgPool, client_order_id: &str) -> Option<Value> {
    let list = core_api::submit::rejections::fetch_rejections(pool, None, 500)
        .await
        .unwrap();
    list.rejections
        .into_iter()
        .find(|r| r.client_order_id == client_order_id)
        .map(|r| serde_json::to_value(r).unwrap())
}

/// `F-34`: after hours on the captured SIP frame as captured, days old.
/// Before, nothing bounded the touch's age out of hours, and the close was
/// sent 15 bps through a bid the market had left. It is now refused with
/// nothing touched, and the refusal is a row the Rejected tab lists, under
/// the caller's key, echoing the extended-hours limit close of the whole
/// position that could not be priced.
#[tokio::test]
#[ignore]
async fn a_stale_quote_refuses_the_close_and_the_refusal_is_recorded() {
    let pool = pool().await;
    seed_aapl_long(&pool).await;
    let (broker, base) = spawn_broker(Some(SIP), "post").await;
    broker.as_captured.store(true, Ordering::SeqCst);
    let key = core_api::submit::order::new_client_order_id();

    let (status, body) = close_as(state(pool.clone(), base), "operator", &key).await;

    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "body: {body}");
    let (code, message) = violation(&body);
    assert_eq!(code, "close_unpriced");
    assert!(message.contains("too old"), "{message}");
    assert_eq!(body["client_order_id"], json!(key));
    assert_eq!(broker.seen(), vec!["quote"], "one read, nothing else");

    let row = rejection_for(&pool, &key).await.expect("a rejection row");
    assert_eq!(row["instrument_id"], json!("AAPL.US"));
    assert_eq!(row["side"], json!("sell"));
    assert_eq!(row["order_type"], json!("limit"));
    assert_eq!(row["qty"], json!("1"));
    assert_eq!(row["violations"][0]["code"], json!("close_unpriced"));
    assert_eq!(
        row["violations"][0]["message"].as_str(),
        Some(message),
        "the row says what the caller was told"
    );
    let submitted: i64 =
        sqlx::query_scalar("SELECT count(*) FROM order_submissions WHERE client_order_id = $1")
            .bind(&key)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(submitted, 0, "nothing was submitted");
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

/// A placed after-hours close and a same-key retry of it, the retry made once
/// `between` has changed what the broker serves. Returns the retry's answer
/// and asserts that the retry reached nothing at the broker.
async fn retry_a_placed_close(between: impl FnOnce(&Broker)) -> (StatusCode, Value, String) {
    let pool = pool().await;
    seed_aapl_long(&pool).await;
    let (broker, base) = spawn_broker(Some(SIP), "post").await;
    let st = state(pool, base);
    let coid = core_api::submit::order::new_client_order_id();

    let (status, body) = close_as(st.clone(), "operator", &coid).await;
    assert_eq!(status, StatusCode::ACCEPTED, "body: {body}");
    let after_first = broker.seen();

    between(&broker);
    let (status, body) = close_as(st, "operator", &coid).await;

    assert_eq!(
        broker.seen(),
        after_first,
        "the retry reached nothing at the broker: no quote, no cancel, no order \
         (it answered {status}: {body})"
    );
    assert_eq!(broker.placed.lock().unwrap().len(), 1);
    (status, body, coid)
}

/// A same-key retry of a close that was placed is answered from its row, as
/// `POST /orders` answers one, before anything is read. Here the quote read
/// now fails: the retry must not be refused `close_unpriced`, "Nothing was
/// sent", about an order that was.
#[tokio::test]
#[ignore]
async fn a_same_key_retry_with_no_quote_is_answered_as_the_duplicate() {
    let (status, body, coid) = retry_a_placed_close(|b| {
        *b.quote.lock().unwrap() = None;
    })
    .await;

    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["duplicate"], true, "{body}");
    assert_eq!(body["client_order_id"], coid.as_str(), "{body}");
    assert_eq!(body["status"], "submitted", "{body}");
}

/// The same, with the placed close resting and reserving the share, as it is
/// until it fills: the retry must not take it for the order in the way and
/// cancel it (`balance_is_reserved`), which leaves the position open and
/// reports the close as placed.
#[tokio::test]
#[ignore]
async fn a_same_key_retry_does_not_cancel_the_close_it_repeats() {
    let (status, body, coid) = retry_a_placed_close(|b| {
        b.reserved.store(true, Ordering::SeqCst);
    })
    .await;

    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["duplicate"], true, "{body}");
    assert_eq!(body["client_order_id"], coid.as_str(), "{body}");
}

/// A service principal's close with no extended-session price is not refused:
/// bot-runtime does not retry a refused exit, so it goes out as the ordinary
/// market order, which queues for the next open, as every unpriced close did
/// before 2026-10-12. After hours on the captured IEX frame, for a bot whose
/// active strategy declares the extended session (without one it may not act
/// out here at all, and the close is a market order anyway).
#[tokio::test]
#[ignore]
async fn a_service_close_with_no_price_queues_a_market_order_for_the_open() {
    let pool = pool().await;
    seed_aapl_long(&pool).await;
    let strategy = seed_active_extended_strategy(&pool).await;
    let (broker, base) = spawn_broker(Some(IEX), "post").await;

    let coid = core_api::submit::order::new_client_order_id();
    let (status, body) = close_as(
        state(pool.clone(), base),
        core_api::auth::session::ROLE_SERVICE,
        &coid,
    )
    .await;
    // Before the asserts, so a failing one leaves no grant behind.
    unseed_strategy(&pool, &strategy).await;

    assert_eq!(status, StatusCode::ACCEPTED, "body: {body}");
    let placed = broker.placed.lock().unwrap().clone();
    assert_eq!(placed.len(), 1, "calls: {:?}", broker.seen());
    assert_eq!(placed[0]["side"], "sell");
    assert_eq!(placed[0]["type"], "market");
    assert!(
        !placed[0]["extended_hours"].as_bool().unwrap_or(false),
        "a market order is never extended-hours: {}",
        placed[0]
    );
}

/// A close that cancelled a resting order first reads its price again before
/// it sends: every paced call since the first read (the position, the list,
/// the cancel, the re-read) has aged that touch. A re-read that prices
/// nothing, here the captured IEX stub, leaves the price read before the
/// cancel, and the close is sent: refusing now would leave the position with
/// neither its stop nor an exit.
#[tokio::test]
#[ignore]
async fn a_close_that_cancelled_first_reads_its_price_again() {
    let pool = pool().await;
    seed_aapl_long(&pool).await;
    let (broker, base) = serve(Broker {
        reserved: AtomicBool::new(true),
        quote_after_cancel: Some(IEX),
        ..broker(Some(SIP), "post")
    })
    .await;

    let (status, body) = close_as_operator(state(pool, base)).await;

    assert_eq!(status, StatusCode::ACCEPTED, "body: {body}");
    let seen = broker.seen();
    let cancel_at = seen
        .iter()
        .position(|c| c.starts_with("cancel "))
        .unwrap_or_else(|| panic!("the reserved share is released first: {seen:?}"));
    let place_at = seen
        .iter()
        .position(|c| c == "place")
        .unwrap_or_else(|| panic!("the close is sent: {seen:?}"));
    // One is the close's own re-read; the other is the risk check's read in
    // `submit_order`, which every close makes.
    let quotes_since_cancel = seen[cancel_at..place_at]
        .iter()
        .filter(|c| c.as_str() == "quote")
        .count();
    assert_eq!(
        quotes_since_cancel, 2,
        "the price is read again between the cancel and the send: {seen:?}"
    );
    let placed = broker.placed.lock().unwrap().clone();
    assert_eq!(placed.len(), 1, "calls: {seen:?}");
    assert_eq!(placed[0]["type"], "limit");
    assert_eq!(placed[0]["extended_hours"], true);
    assert_eq!(
        placed[0]["limit_price"], "335.52",
        "the re-read priced nothing, so the SIP price read before the cancel stands"
    );
}

/// An active strategy declaring the extended session for AAPL.US, which is
/// what entitles a service principal to act outside regular hours
/// (`strategy_registry::db::active_extended_sessions_covering`). The shipped
/// example spec, made an AAPL equity spec as `strategy_registry_http_it`
/// makes one, approved and activated by SQL: how it came to be active is not
/// under test. Returns its id for [`unseed_strategy`].
async fn seed_active_extended_strategy(pool: &sqlx::PgPool) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let id = format!("close-ext-{nanos}");
    let mut spec: Value = serde_json::from_str(include_str!(
        "../../../contracts/schemas/examples/btc-reversion-v1.json"
    ))
    .unwrap();
    spec["id"] = json!(id);
    spec["universe"]["asset_class"] = json!("us_equity");
    spec["universe"]["symbols"] = json!(["AAPL.US"]);
    spec["schedule"]["sessions"] = json!("extended");
    sqlx::query("INSERT INTO strategies (id, version, spec, status) VALUES ($1, 1, $2, 1)")
        .bind(&id)
        .bind(&spec)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO strategy_active_versions (id, version, activated_by) VALUES ($1, 1, 'it')",
    )
    .bind(&id)
    .execute(pool)
    .await
    .unwrap();
    assert!(
        core_api::strategy_registry::db::active_extended_sessions_covering(pool, "AAPL.US")
            .await
            .unwrap(),
        "the seeded strategy must grant the extended session"
    );
    id
}

async fn unseed_strategy(pool: &sqlx::PgPool, id: &str) {
    sqlx::query("DELETE FROM strategy_active_versions WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM strategies WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
}
