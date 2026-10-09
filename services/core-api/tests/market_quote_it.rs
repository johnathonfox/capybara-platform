//! `GET /market/quote/{instrument_id}` through the real submit router, against
//! a stub Alpaca latest-quote endpoint. It needs no database: the route reads
//! only the broker, the quote cache and the optional marketdata pool, so the
//! pool here is lazy and never connects.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Router;
use core_api::auth::session::{AuthedUser, ROLE_ADMIN, ROLE_SERVICE};
use core_api::risk::asset::AssetCache;
use core_api::risk::context::RiskLimits;
use core_api::risk::gap_stats::GapStatsCache;
use core_api::submit::alpaca::TradingClient;
use core_api::submit::{router, SubmitState};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

/// What the stub answers: `Some((bid, ask))` or a 500. It keeps the last
/// query string it was sent, so a test can see which feed was asked for.
struct Broker {
    calls: AtomicUsize,
    quote: Mutex<Option<(&'static str, &'static str)>>,
    last_query: Mutex<String>,
}

async fn spawn_broker() -> (Arc<Broker>, String) {
    let broker = Arc::new(Broker {
        calls: AtomicUsize::new(0),
        quote: Mutex::new(Some(("334.60", "334.64"))),
        last_query: Mutex::new(String::new()),
    });
    let b = broker.clone();
    let app = Router::new().fallback(move |req: Request| {
        let b = b.clone();
        async move {
            let path = req.uri().path().to_string();
            if path != "/v2/stocks/quotes/latest" && !path.ends_with("/latest/quotes") {
                return StatusCode::NOT_FOUND.into_response();
            }
            b.calls.fetch_add(1, Ordering::SeqCst);
            *b.last_query.lock().unwrap() = req.uri().query().unwrap_or_default().to_string();
            let symbol = req
                .uri()
                .query()
                .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("symbols=")))
                .unwrap_or_default()
                // A crypto pair's slash arrives encoded.
                .replace("%2F", "/");
            match *b.quote.lock().unwrap() {
                Some((bp, ap)) => {
                    let mut quotes = serde_json::Map::new();
                    quotes.insert(
                        symbol,
                        json!({"t": chrono::Utc::now().to_rfc3339(), "bp": bp, "bs": "1",
                               "ap": ap, "as": "1", "bx": "Q", "ax": "P"}),
                    );
                    axum::Json(json!({ "quotes": quotes })).into_response()
                }
                None => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            }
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

fn state(base: String) -> SubmitState {
    state_with_feed(base, None)
}

fn state_with_feed(base: String, feed: Option<alpaca_rs_client::data::DataFeed>) -> SubmitState {
    SubmitState {
        pool: PgPoolOptions::new()
            .connect_lazy("postgres://unused:unused@127.0.0.1:1/unused")
            .unwrap(),
        client: Arc::new(
            TradingClient::new(
                base.clone(),
                base,
                "stub-key".to_string(),
                "stub-secret".to_string(),
                Duration::from_millis(1),
                Duration::from_secs(10),
                Duration::from_secs(5),
            )
            .with_equity_quote_feed(feed),
        ),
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

fn user(role: &str) -> AuthedUser {
    AuthedUser {
        username: format!("it-{role}"),
        role: role.to_string(),
        csrf_token: String::new(),
    }
}

async fn get(app: &Router, uri: &str, role: Option<&str>) -> (StatusCode, Value) {
    let mut req = Request::get(uri).body(Body::empty()).unwrap();
    if let Some(r) = role {
        req.extensions_mut().insert(user(r));
    }
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn the_ticket_reads_the_risk_quote_once_per_window() {
    let (broker, base) = spawn_broker().await;
    let app = router(state(base));
    let (status, j) = get(&app, "/market/quote/AAPL.US", Some(ROLE_ADMIN)).await;
    assert_eq!(status, StatusCode::OK, "{j}");
    assert_eq!(j["instrument_id"], "AAPL.US");
    assert_eq!(j["bid"], "334.60");
    assert_eq!(j["ask"], "334.64");
    assert_eq!(j["quote_source"], "broker");
    assert!(j["quote_unavailable"].is_null());
    assert!(j["quote_ts_ns"].as_i64().unwrap() > 0);
    // Unpinned: the request names no feed, and the answer claims no tape. The
    // exchange codes pass through as Alpaca sent them.
    assert!(!broker.last_query.lock().unwrap().contains("feed="));
    assert!(j["quote_feed"].is_null(), "{j}");
    assert_eq!(j["bid_exchange"], "Q");
    assert_eq!(j["ask_exchange"], "P");
    // No marketdata pool on this core-api: no last close, and it says why.
    assert!(j["last_close"].is_null());
    assert_eq!(j["last_unavailable"], "no_marketdata");

    // A second read inside the window is the cached answer: still one broker
    // call, and the same answer.
    let (_, again) = get(&app, "/market/quote/AAPL.US", Some(ROLE_ADMIN)).await;
    assert_eq!(again, j);
    assert_eq!(broker.calls.load(Ordering::SeqCst), 1);
}

/// `ALPACA_QUOTE_FEED=sip` reaches the wire as `feed=sip`, and the answer
/// names the tape it asked for.
#[tokio::test]
async fn a_pinned_feed_is_asked_for_and_named() {
    let (broker, base) = spawn_broker().await;
    let app = router(state_with_feed(
        base,
        core_api::submit::alpaca::parse_equity_quote_feed("sip").unwrap(),
    ));
    let (status, j) = get(&app, "/market/quote/AAPL.US", Some(ROLE_ADMIN)).await;
    assert_eq!(status, StatusCode::OK, "{j}");
    let q = broker.last_query.lock().unwrap().clone();
    assert!(q.split('&').any(|kv| kv == "feed=sip"), "{q}");
    assert_eq!(j["quote_feed"], "sip");
    assert_eq!(j["bid"], "334.60");

    // Crypto has no feed to pick: none is sent, whatever equities are pinned
    // to, and the answer says the quote is Alpaca's crypto one.
    let (status, j) = get(&app, "/market/quote/BTC-USD.X", Some(ROLE_ADMIN)).await;
    assert_eq!(status, StatusCode::OK, "{j}");
    let q = broker.last_query.lock().unwrap().clone();
    assert!(!q.contains("feed="), "{q}");
    assert_eq!(j["quote_feed"], "crypto");
}

#[tokio::test]
async fn a_broker_failure_is_named_never_a_zero_price() {
    let (broker, base) = spawn_broker().await;
    *broker.quote.lock().unwrap() = None;
    let app = router(state(base));
    let (status, j) = get(&app, "/market/quote/AAPL.US", Some(ROLE_ADMIN)).await;
    assert_eq!(status, StatusCode::OK, "{j}");
    assert!(j["bid"].is_null() && j["ask"].is_null(), "{j}");
    assert_eq!(j["quote_unavailable"], "broker_error");
}

#[tokio::test]
async fn an_unknown_instrument_costs_no_broker_call() {
    let (broker, base) = spawn_broker().await;
    let app = router(state(base));
    let (status, j) = get(&app, "/market/quote/NOPE.XX", Some(ROLE_ADMIN)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{j}");
    assert_eq!(j["error"], "unknown_instrument");
    assert_eq!(broker.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn bots_do_not_read_the_ticket_quote() {
    let (broker, base) = spawn_broker().await;
    let app = router(state(base));
    let (status, _) = get(&app, "/market/quote/AAPL.US", Some(ROLE_SERVICE)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = get(&app, "/market/quote/AAPL.US", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(broker.calls.load(Ordering::SeqCst), 0);
}
