//! Redis-gated ws end-to-end. Run with a throwaway redis:7 and
//! `GATEWAY_TEST_REDIS=redis://localhost:6399 cargo test -p gateway --test ws_it -- --ignored`.

use std::time::Duration;

use axum::routing::get;
use axum::Router;
use futures_util::{SinkExt, StreamExt};
use gateway::events::{QuoteUpdate, ServerMsg};
use gateway::ingest::Broadcast;
use gateway::ws::{ws_route, WsState};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as TMsg;

/// Both tests share one Redis and each FLUSHALLs, so they must not run
/// concurrently. Serialize regardless of `--test-threads`; tokio's Mutex does
/// not poison.
static REDIS_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn redis_conn() -> gateway::lvc::Conn {
    let url = std::env::var("GATEWAY_TEST_REDIS").expect("GATEWAY_TEST_REDIS");
    let client = redis::Client::open(url).unwrap();
    let mut c = client.get_multiplexed_async_connection().await.unwrap();
    let _: () = redis::cmd("FLUSHALL").query_async(&mut c).await.unwrap();
    c
}

/// Mock core-api: /auth/me returns 200 iff the cookie contains "valid".
async fn spawn_mock_core_api() -> String {
    let app = Router::new().route(
        "/auth/me",
        get(|headers: axum::http::HeaderMap| async move {
            let ok = headers
                .get(axum::http::header::COOKIE)
                .and_then(|v| v.to_str().ok())
                .map(|c| c.contains("valid"))
                .unwrap_or(false);
            if ok {
                axum::http::StatusCode::OK
            } else {
                axum::http::StatusCode::UNAUTHORIZED
            }
        }),
    );
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    format!("http://{addr}")
}

async fn spawn_gateway(tx: Broadcast, conn: gateway::lvc::Conn, core_api_url: String) -> String {
    let state = WsState {
        conn,
        tx,
        http: reqwest::Client::new(),
        core_api_url,
        conflate: Duration::from_millis(30),
        max_instruments: 100,
    };
    let app = ws_route(state);
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    format!("ws://{addr}/ws")
}

fn q(inst: &str, bid: &str) -> QuoteUpdate {
    QuoteUpdate {
        instrument_id: inst.into(),
        bid_px: bid.into(),
        bid_sz: "1".into(),
        ask_px: "1".into(),
        ask_sz: "1".into(),
        mid: String::new(),
        ts_ns: 1,
    }
}

#[tokio::test]
#[ignore]
async fn unauthenticated_upgrade_is_rejected() {
    let _serial = REDIS_SERIAL.lock().await;
    let conn = redis_conn().await;
    let (tx, _rx) = broadcast::channel(64);
    let core = spawn_mock_core_api().await;
    let ws_url = spawn_gateway(tx, conn, core).await;

    // No "valid" cookie → the upgrade handshake must fail (non-101).
    let res = tokio_tungstenite::connect_async(&ws_url).await;
    assert!(
        res.is_err(),
        "expected upgrade rejection without a valid cookie"
    );
}

#[tokio::test]
#[ignore]
async fn subscribe_snapshot_then_quote_update() {
    let _serial = REDIS_SERIAL.lock().await;
    let mut conn = redis_conn().await;
    gateway::lvc::set_quote(&mut conn, &q("AAPL.US", "100"))
        .await
        .unwrap();
    let (tx, _rx) = broadcast::channel(64);
    let core = spawn_mock_core_api().await;
    let ws_url = spawn_gateway(tx.clone(), conn, core).await;

    let mut req = ws_url.into_client_request().unwrap();
    req.headers_mut()
        .insert("Cookie", "session=valid-abc".parse().unwrap());
    let (mut sock, _) = tokio_tungstenite::connect_async(req).await.unwrap();

    sock.send(TMsg::Text(
        r#"{"type":"subscribe","instruments":["AAPL.US"]}"#.into(),
    ))
    .await
    .unwrap();

    // First server frame: snapshot containing the seeded quote.
    let snap = next_json(&mut sock).await;
    assert_eq!(snap["type"], "snapshot");
    assert_eq!(snap["quotes"][0]["bid_px"], "100");

    // Broadcast a fresh quote; expect a conflated quote.update.
    tokio::time::sleep(Duration::from_millis(10)).await;
    tx.send(ServerMsg::Quote(q("AAPL.US", "101"))).unwrap();
    let upd = next_json(&mut sock).await;
    assert_eq!(upd["type"], "quote.update");
    assert_eq!(upd["bid_px"], "101");
}

/// Spec finding I1: account state is not filtered by the quote subscription.
/// The client subscribes to AAPL.US only, and must still receive (a) a
/// snapshot position for SPY.US, which it never subscribed to and which has
/// no order, and (b) a live order.update for BTC-USD.X.
#[tokio::test]
#[ignore]
async fn account_state_reaches_an_instrument_the_client_never_subscribed_to() {
    let _serial = REDIS_SERIAL.lock().await;
    let mut conn = redis_conn().await;
    gateway::lvc::set_quote(&mut conn, &q("AAPL.US", "100"))
        .await
        .unwrap();
    // A held position on an instrument with no quote subscription and no
    // order — exactly the row the old filter dropped.
    gateway::lvc::set_position(&mut conn, "SPY.US", "7")
        .await
        .unwrap();

    let (tx, _rx) = broadcast::channel(64);
    let core = spawn_mock_core_api().await;
    let ws_url = spawn_gateway(tx.clone(), conn, core).await;

    let mut req = ws_url.into_client_request().unwrap();
    req.headers_mut()
        .insert("Cookie", "session=valid-abc".parse().unwrap());
    let (mut sock, _) = tokio_tungstenite::connect_async(req).await.unwrap();

    sock.send(TMsg::Text(
        r#"{"type":"subscribe","instruments":["AAPL.US"]}"#.into(),
    ))
    .await
    .unwrap();

    let snap = next_json(&mut sock).await;
    assert_eq!(snap["type"], "snapshot");
    let positions = snap["positions"].as_array().expect("positions array");
    assert!(
        positions
            .iter()
            .any(|p| p["instrument_id"] == "SPY.US" && p["net_qty"] == "7"),
        "unsubscribed position missing from snapshot: {positions:?}"
    );

    // A live order on a third instrument, also never subscribed.
    tokio::time::sleep(Duration::from_millis(10)).await;
    tx.send(ServerMsg::Order(gateway::events::OrderUpdate {
        order_id: "o-btc-1".into(),
        instrument_id: "BTC-USD.X".into(),
        side: "buy".into(),
        status: "filled".into(),
        qty: "0.001".into(),
        filled_qty: "0.001".into(),
        avg_fill_px: "65806.2".into(),
        ts_ns: 11,
    }))
    .unwrap();

    let upd = next_json(&mut sock).await;
    assert_eq!(upd["type"], "order.update");
    assert_eq!(upd["instrument_id"], "BTC-USD.X");
    assert_eq!(upd["status"], "filled");
}

/// A 5s bound on "wait for the next server frame." Missing frame => a clean,
/// readable test failure instead of hanging until the harness's own timeout
/// kills the process with no diagnostic (that happened for real: a reviewer
/// re-ran an earlier version of this test against pre-fix code and it hung
/// for 60s with no output before being killed — a regression test that
/// cannot fail is worthless).
const NEXT_FRAME_TIMEOUT: Duration = Duration::from_secs(5);

async fn next_json<S>(sock: &mut S) -> serde_json::Value
where
    S: StreamExt<Item = Result<TMsg, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    tokio::time::timeout(NEXT_FRAME_TIMEOUT, async {
        loop {
            match sock.next().await.unwrap().unwrap() {
                TMsg::Text(t) => return serde_json::from_str(&t).unwrap(),
                _ => continue,
            }
        }
    })
    .await
    .expect("timed out waiting for next server frame")
}
