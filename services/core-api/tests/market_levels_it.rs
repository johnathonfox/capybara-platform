//! `GET /market/levels/{instrument_id}` through the real submit router,
//! against a stub Alpaca daily-bars endpoint. No database: the route reads
//! the broker and the optional marketdata pool (absent here, so no gap line).
//!
//! The stub's bars are a test double for the route's logic. The wire shape
//! is pinned separately by the captured frame's golden test (`market_data_golden`).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Router;
use chrono::{Datelike, TimeZone, Weekday};
use contracts::idea::Direction;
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
use trade_idea::levels::Ohlc;

/// `sessions` daily bars, each a completed weekday before today (Eastern),
/// stamped at Eastern midnight as Alpaca stamps them. Every query string is
/// kept. `refuse_sip` answers `feed=sip` with that status.
struct Broker {
    calls: AtomicUsize,
    sessions: Mutex<usize>,
    queries: Mutex<Vec<String>>,
    paths: Mutex<Vec<String>>,
    refuse_sip: Mutex<Option<u16>>,
}

/// The stub's bars, oldest first, as (Eastern date, high, low, close).
fn stub_bars(sessions: usize) -> Vec<(chrono::NaiveDate, Ohlc)> {
    let today = chrono::Utc::now()
        .with_timezone(&chrono_tz::America::New_York)
        .date_naive();
    let mut day = today;
    let mut out = Vec::new();
    while out.len() < sessions {
        day = day.pred_opt().unwrap();
        if matches!(day.weekday(), Weekday::Sat | Weekday::Sun) {
            continue;
        }
        let i = Decimal::from(out.len() as i64 % 4);
        out.push((
            day,
            Ohlc {
                high: Decimal::from(101) + i,
                low: Decimal::from(99) - i / Decimal::TWO,
                close: Decimal::from(100) + i / Decimal::from(4),
            },
        ));
    }
    out.reverse();
    out
}

async fn spawn_broker(sessions: usize) -> (Arc<Broker>, String) {
    let broker = Arc::new(Broker {
        calls: AtomicUsize::new(0),
        sessions: Mutex::new(sessions),
        queries: Mutex::new(Vec::new()),
        paths: Mutex::new(Vec::new()),
        refuse_sip: Mutex::new(None),
    });
    let b = broker.clone();
    let app = Router::new().fallback(move |req: Request| {
        let b = b.clone();
        async move {
            let path = req.uri().path().to_string();
            let Some(symbol) = path
                .strip_prefix("/v2/stocks/")
                .and_then(|p| p.strip_suffix("/bars"))
            else {
                return StatusCode::NOT_FOUND.into_response();
            };
            b.calls.fetch_add(1, Ordering::SeqCst);
            let query = req.uri().query().unwrap_or_default().to_string();
            b.queries.lock().unwrap().push(query.clone());
            b.paths.lock().unwrap().push(path.clone());
            if query.split('&').any(|kv| kv == "feed=sip") {
                if let Some(code) = *b.refuse_sip.lock().unwrap() {
                    let body =
                        json!({"message": "subscription does not permit querying recent SIP data"});
                    return (StatusCode::from_u16(code).unwrap(), axum::Json(body)).into_response();
                }
            }
            let n = *b.sessions.lock().unwrap();
            let bars: Vec<Value> = stub_bars(n)
                .into_iter()
                .map(|(d, o)| {
                    let midnight = chrono_tz::America::New_York
                        .from_local_datetime(&d.and_hms_opt(0, 0, 0).unwrap())
                        .unwrap()
                        .with_timezone(&chrono::Utc);
                    json!({"t": midnight.to_rfc3339(), "o": o.close, "h": o.high, "l": o.low,
                           "c": o.close, "v": 1000, "n": 10, "vw": o.close})
                })
                .collect();
            axum::Json(json!({"bars": bars, "symbol": symbol, "next_page_token": null}))
                .into_response()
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

fn state(base: String, feed: Option<alpaca_rs_client::data::DataFeed>) -> SubmitState {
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

async fn get(app: &Router, uri: &str, role: Option<&str>) -> (StatusCode, Value) {
    let mut req = Request::get(uri).body(Body::empty()).unwrap();
    if let Some(r) = role {
        req.extensions_mut().insert(AuthedUser {
            username: format!("it-{r}"),
            role: r.to_string(),
            csrf_token: String::new(),
        });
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

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

#[tokio::test]
async fn levels_are_atr_multiples_from_the_entry_and_one_read_a_phase() {
    let (broker, base) = spawn_broker(30).await;
    let app = router(state(base, None));
    let (status, j) = get(
        &app,
        "/market/levels/AAPL.US?side=buy&entry=100.00",
        Some(ROLE_ADMIN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{j}");
    assert_eq!(j["available"], true, "{j}");
    // The same arithmetic the crate pins, over the same completed bars.
    let ohlc: Vec<Ohlc> = stub_bars(30).into_iter().map(|(_, o)| o).collect();
    let atr = trade_idea::levels::atr(&ohlc, 14).unwrap();
    let s = trade_idea::levels::suggest(Direction::Long, d("100"), atr, d("1"), d("2")).unwrap();
    assert_eq!(j["stop"], s.stop.normalize().to_string(), "{j}");
    assert_eq!(j["target"], s.target.normalize().to_string(), "{j}");
    assert_eq!(j["entry"], "100");
    assert_eq!(j["side"], "buy");
    assert_eq!(j["atr_mult"], "1");
    assert_eq!(j["reward_mult"], "2");
    assert_eq!(j["bars_used"], 30);
    assert_eq!(
        j["bars_through"],
        stub_bars(30).last().unwrap().0.to_string(),
        "{j}"
    );
    assert!(d(j["risk_reward"].as_str().unwrap()) >= d("2"), "{j}");
    // Unpinned: no feed asked, none claimed. No marketdata here: no gap line,
    // and it says why.
    assert!(j["bars_feed"].is_null());
    assert!(j["gap"].is_null());
    assert_eq!(j["gap_unknown_reason"], "marketdata_unavailable");
    assert_eq!(j["gap_wider_than_stop"], false);

    let q = broker.queries.lock().unwrap()[0].clone();
    for part in ["timeframe=1Day", "adjustment=split", "sort=asc", "start="] {
        assert!(q.contains(part), "{part} missing from {q}");
    }
    assert!(!q.contains("feed="), "{q}");
    // No limit of ours: the SDK's own page size (10000) holds the whole
    // window, so one request answers and no unpaced second page is followed.
    assert!(q.contains("limit=10000"), "{q}");
    assert_eq!(broker.paths.lock().unwrap()[0], "/v2/stocks/AAPL/bars");

    // Another entry and side for the same symbol in the same phase: the
    // bars are reused, so no second broker call.
    let (status, short) = get(
        &app,
        "/market/levels/AAPL.US?side=sell&entry=100",
        Some(ROLE_ADMIN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{short}");
    assert!(d(short["stop"].as_str().unwrap()) > d("100"), "{short}");
    assert!(d(short["target"].as_str().unwrap()) < d("100"), "{short}");
    assert_eq!(broker.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_pinned_feed_is_asked_for_and_a_refused_one_falls_back_and_says_so() {
    let (broker, base) = spawn_broker(30).await;
    let app = router(state(base, Some(alpaca_rs_client::data::DataFeed::Sip)));
    let (status, j) = get(
        &app,
        "/market/levels/AAPL.US?side=buy&entry=100",
        Some(ROLE_ADMIN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{j}");
    assert_eq!(j["bars_feed"], "sip");
    assert!(j["bars_feed_refused"].is_null());
    assert!(broker.queries.lock().unwrap()[0].contains("feed=sip"));

    let (broker, base) = spawn_broker(30).await;
    *broker.refuse_sip.lock().unwrap() = Some(403);
    let app = router(state(base, Some(alpaca_rs_client::data::DataFeed::Sip)));
    let (status, j) = get(
        &app,
        "/market/levels/AAPL.US?side=buy&entry=100",
        Some(ROLE_ADMIN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{j}");
    assert_eq!(j["available"], true);
    assert!(j["bars_feed"].is_null(), "{j}");
    assert_eq!(j["bars_feed_refused"], "sip");
    let qs = broker.queries.lock().unwrap().clone();
    assert_eq!(qs.len(), 2);
    assert!(!qs[1].contains("feed="), "{qs:?}");
}

#[tokio::test]
async fn too_little_history_is_an_answer_not_an_error() {
    let (_broker, base) = spawn_broker(10).await;
    let app = router(state(base, None));
    let (status, j) = get(
        &app,
        "/market/levels/F.US?side=buy&entry=12.34",
        Some(ROLE_ADMIN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{j}");
    assert_eq!(j["available"], false);
    assert_eq!(
        j["unavailable_reason"],
        "only 10 completed daily bars (15 needed)"
    );
    assert!(j["stop"].is_null() && j["target"].is_null());
}

#[tokio::test]
async fn what_it_refuses_and_who_may_ask() {
    let (broker, base) = spawn_broker(30).await;
    let app = router(state(base, None));
    for (uri, status, error) in [
        (
            "/market/levels/NOPE.X?side=buy&entry=10",
            StatusCode::NOT_FOUND,
            "unknown_instrument",
        ),
        (
            "/market/levels/BTC-USD.X?side=buy&entry=10",
            StatusCode::UNPROCESSABLE_ENTITY,
            "not_an_equity",
        ),
        (
            "/market/levels/AAPL.US?side=hold&entry=10",
            StatusCode::UNPROCESSABLE_ENTITY,
            "bad_side",
        ),
        (
            "/market/levels/AAPL.US?side=buy&entry=100.005",
            StatusCode::UNPROCESSABLE_ENTITY,
            "bad_entry",
        ),
        (
            "/market/levels/AAPL.US?side=buy&entry=-1",
            StatusCode::UNPROCESSABLE_ENTITY,
            "bad_entry",
        ),
        (
            "/market/levels/AAPL.US?side=buy&entry=abc",
            StatusCode::UNPROCESSABLE_ENTITY,
            "bad_entry",
        ),
    ] {
        let (got, j) = get(&app, uri, Some(ROLE_ADMIN)).await;
        assert_eq!(got, status, "{uri}: {j}");
        assert_eq!(j["error"], error, "{uri}");
    }
    // A missing or unknown parameter is refused before anything is read.
    for uri in [
        "/market/levels/AAPL.US?side=buy",
        "/market/levels/AAPL.US?side=buy&entry=10&k=3",
    ] {
        let (got, _) = get(&app, uri, Some(ROLE_ADMIN)).await;
        assert_eq!(got, StatusCode::BAD_REQUEST, "{uri}");
    }
    // Humans only, like the quote strip.
    let ok = "/market/levels/AAPL.US?side=buy&entry=100";
    assert_eq!(
        get(&app, ok, Some(ROLE_SERVICE)).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(get(&app, ok, None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(broker.calls.load(Ordering::SeqCst), 0);
}
