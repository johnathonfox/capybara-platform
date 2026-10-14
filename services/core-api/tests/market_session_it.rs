//! The session chip and order routing share one `/v3/clock` read (gap #23).
//!
//! No database: a stub broker serves `/v3/clock` and counts the calls. The
//! stub's body is built here, as `protect_sweep_it.rs`'s is, because this
//! tests the CACHE, not the decoding. Decoding is pinned against captured
//! frames elsewhere.
//!
//! `cargo test -p core-api --test market_session_it`

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::time::Duration;

use axum::{body::Body, extract::Request, http::StatusCode, response::IntoResponse, Router};
use core_api::market_session::{router, MarketSessionState};
use core_api::submit::alpaca::TradingClient;
use serde_json::json;
use tower::ServiceExt;

struct Broker {
    calls: AtomicUsize,
    /// The phase token to answer with; `None` answers 404 ("cannot say").
    phase: Mutex<Option<&'static str>>,
    /// Seconds added to the clock's own `timestamp` (its phase stays an hour
    /// from now): a negative day is an answer the broker gave yesterday.
    stamp_offset_secs: Mutex<i64>,
}

async fn stub(phase: Option<&'static str>) -> (Arc<Broker>, Arc<TradingClient>) {
    let broker = Arc::new(Broker {
        calls: AtomicUsize::new(0),
        phase: Mutex::new(phase),
        stamp_offset_secs: Mutex::new(0),
    });
    let b = broker.clone();
    let app = Router::new().fallback(move |req: Request| {
        let b = b.clone();
        async move {
            if req.uri().path() != "/v3/clock" {
                return StatusCode::NOT_FOUND.into_response();
            }
            b.calls.fetch_add(1, Ordering::SeqCst);
            let Some(phase) = *b.phase.lock().unwrap() else {
                return StatusCode::NOT_FOUND.into_response();
            };
            let now = chrono::Utc::now();
            let later = (now + chrono::Duration::hours(1)).to_rfc3339();
            let stamp = now + chrono::Duration::seconds(*b.stamp_offset_secs.lock().unwrap());
            axum::Json(json!({"clocks": [{
                "market": {"acronym": "NYSE", "name": "New York Stock Exchange",
                           "timezone": "America/New_York", "mic": "XNYS", "bic": null},
                "timestamp": stamp.to_rfc3339(), "is_market_day": true,
                "next_market_open": later, "next_market_close": later,
                "phase": phase, "phase_until": later
            }]}))
            .into_response()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = TradingClient::new(
        base.clone(),
        base,
        "stub-key".into(),
        "stub-secret".into(),
        Duration::from_millis(1),
        Duration::from_secs(5),
        Duration::from_secs(5),
    );
    (broker, Arc::new(client))
}

async fn get(client: Arc<TradingClient>) -> serde_json::Value {
    let res = router(MarketSessionState {
        client: Some(client),
    })
    .oneshot(
        Request::builder()
            .uri("/market/session")
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = axum::body::to_bytes(res.into_body(), 1 << 16)
        .await
        .unwrap();
    serde_json::from_slice(&body).unwrap()
}

fn now() -> i64 {
    common::time::now_unix_ns()
}

#[tokio::test]
async fn the_chip_and_routing_share_one_broker_read_per_phase() {
    let (broker, client) = stub(Some("post")).await;
    let j = get(client.clone()).await;
    assert_eq!(j["source"], "broker");
    assert_eq!(j["phase"], "after_hours");
    assert_eq!(j["broker_phase"], "post");
    assert_eq!(j["is_market_day"], true);
    assert!(j["fallback_reason"].is_null());

    // Routing reads the same cached clock: no second call.
    assert_eq!(
        client.us_session_phase(now()).await,
        Some(common::session::UsSessionPhase::AfterHours)
    );
    let _ = get(client.clone()).await;
    assert_eq!(
        client.us_session_phase_or_fixed(now()).await,
        common::session::UsSessionPhase::AfterHours
    );
    assert_eq!(broker.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_unmodelled_phase_is_cached_and_answered_from_the_schedule() {
    let (broker, client) = stub(Some("lunch")).await;
    let j = get(client.clone()).await;
    assert_eq!(j["source"], "schedule");
    assert_eq!(j["fallback_reason"], "broker_phase_unmodelled");
    assert_eq!(j["broker_phase"], "lunch");
    assert!(j["is_market_day"].is_null());
    assert_eq!(client.us_session_phase(now()).await, None);
    let _ = get(client.clone()).await;
    assert_eq!(
        broker.calls.load(Ordering::SeqCst),
        1,
        "held until its own phase_until, not re-read on every order"
    );
}

#[tokio::test]
async fn a_broker_that_cannot_say_is_asked_again_next_time() {
    let (broker, client) = stub(None).await;
    let j = get(client.clone()).await;
    assert_eq!(j["source"], "schedule");
    assert_eq!(j["fallback_reason"], "broker_unreachable");
    assert_eq!(broker.calls.load(Ordering::SeqCst), 1);

    // The broker recovers: the next read asks again and is believed.
    *broker.phase.lock().unwrap() = Some("core");
    let j = get(client.clone()).await;
    assert_eq!(
        (j["source"].as_str(), j["phase"].as_str()),
        (Some("broker"), Some("regular"))
    );
    assert_eq!(broker.calls.load(Ordering::SeqCst), 2);
}

/// The cache holds to the end of the New York date the broker answered on,
/// so a date-bound fact (`is_market_day`) is never served for another date.
/// An answer stamped yesterday is read again on every call, and the route
/// does not repeat yesterday's `is_market_day` as today's.
#[tokio::test]
async fn an_answer_from_another_date_is_not_held() {
    let (broker, client) = stub(Some("closed")).await;
    *broker.stamp_offset_secs.lock().unwrap() = -86_400;
    let j = get(client.clone()).await;
    assert_eq!(j["source"], "broker");
    assert!(j["is_market_day"].is_null(), "{j}");
    let _ = client.session_clock(now()).await;
    assert_eq!(broker.calls.load(Ordering::SeqCst), 2);

    // Stamped today: held until its phase ends.
    *broker.stamp_offset_secs.lock().unwrap() = 0;
    let j = get(client.clone()).await;
    assert_eq!(j["is_market_day"], true);
    let _ = client.session_clock(now()).await;
    assert_eq!(broker.calls.load(Ordering::SeqCst), 3);
}
