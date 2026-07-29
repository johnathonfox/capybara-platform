//! One-time golden-fixture capture: connect to a **running gateway** as an
//! ordinary websocket client and write every text frame it sends, verbatim,
//! one per line.
//!
//! This is not a test of anything — it is the reproducible recipe recorded
//! in `crates/contracts/tests/fixtures/PROVENANCE.md`, kept in the repo so
//! the fixture can be regenerated the same way it was made. It is
//! `#[ignore]`d and env-gated so it never runs in CI.
//!
//! Deliberately a plain client, NOT a capture tee inside `gateway::ws`: a
//! general tee for the client websocket is its own slice, and this needs to
//! record exactly the bytes a browser would receive.
//!
//! **Why this drives Redis directly instead of a full k3d/Tilt stack with a
//! real broker order:** this capture was performed on a read-only branch
//! (SP3 Branch 2) where placing, modifying, cancelling, or closing an order
//! — or contacting the broker at all — is out of scope. The gateway's own
//! `run_orders`/`run_quotes` consumers (`services/gateway/src/ingest.rs`)
//! finish a decoded bus event by writing it to the Redis LVC via
//! `gateway::lvc::set_*`, then broadcasting it on the in-process channel.
//! Those two writes are the consumers' *outputs*, not their whole body —
//! `run_orders` also computes the position delta first
//! (`resolve_old_position`, prior-order reads, the unknown-side refusal),
//! and that computation is NOT exercised here. This harness supplies
//! already-computed LVC state and performs those two output steps — the same
//! `set_quote`/`set_order`/`set_position`/`add_order_id` calls `ingest.rs`
//! uses, followed by the same `tx.send(ServerMsg::...)` — instead of
//! decoding the event from a Kafka topic first. From that point on nothing
//! is different: the same `ws_route`/`WsState`/`Conflator`/`snapshot::build`
//! production code builds and serializes every frame below, and it travels
//! over a real TCP websocket to a real client. What is NOT real is the
//! *provenance of the order/quote/position content itself* — it did not
//! arrive from Alpaca over `broker.order_updates.v1` in this run. See
//! `PROVENANCE.md` for the precise line between the two.
//!
//! Usage, with the throwaway `capy-gw-test-redis` container from prior SP3
//! Branch 2 tasks already up (`docker run -d --name capy-gw-test-redis -p
//! 6399:6379 redis:7`, or reuse the one already running):
//!
//! ```sh
//! GATEWAY_TEST_REDIS=redis://localhost:6399 \
//! GATEWAY_CAPTURE_OUT=crates/contracts/tests/fixtures/gateway_ws_frames.ndjson \
//!   cargo test -p gateway --test capture_ws -- --ignored --nocapture
//! ```

use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::routing::get;
use axum::Router;
use futures_util::{SinkExt, StreamExt};
use gateway::events::{OrderUpdate, PositionUpdate, QuoteUpdate, ServerMsg};
use gateway::ingest::Broadcast;
use gateway::ws::{ws_route, WsState};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as TMsg;

fn now_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock before epoch")
        .as_nanos() as i64
}

async fn redis_conn() -> gateway::lvc::Conn {
    let url = std::env::var("GATEWAY_TEST_REDIS")
        .expect("GATEWAY_TEST_REDIS must be set (see PROVENANCE.md / module docs)");
    let client = redis::Client::open(url).expect("valid redis url");
    let mut c = client
        .get_multiplexed_async_connection()
        .await
        .expect("redis reachable");
    let _: () = redis::cmd("FLUSHALL")
        .query_async(&mut c)
        .await
        .expect("flushall");
    c
}

/// Mock core-api: `/auth/me` returns 200 iff the cookie contains "valid" —
/// same shape as `services/gateway/tests/ws_it.rs`'s mock, reused here so
/// this capture exercises the identical upgrade-gate code path
/// (`gateway::auth::authenticate`) as the real deployment.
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

async fn next_text<S>(sock: &mut S) -> String
where
    S: StreamExt<Item = Result<TMsg, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match sock.next().await.unwrap().unwrap() {
                TMsg::Text(t) => return t.to_string(),
                _ => continue,
            }
        }
    })
    .await
    .expect("timed out waiting for next server frame")
}

#[tokio::test]
#[ignore]
async fn capture_gateway_ws_frames() {
    let out_path = std::env::var("GATEWAY_CAPTURE_OUT")
        .unwrap_or_else(|_| "crates/contracts/tests/fixtures/gateway_ws_frames.ndjson".into());

    let mut conn = redis_conn().await;

    // --- Seed real LVC state, exactly as ingest.rs's consumers would have
    // written it from a decoded bus event. No broker was contacted; see the
    // module doc and PROVENANCE.md.
    gateway::lvc::set_quote(
        &mut conn,
        &QuoteUpdate {
            instrument_id: "AAPL.US".into(),
            bid_px: "231.14".into(),
            bid_sz: "3".into(),
            ask_px: "231.18".into(),
            ask_sz: "5".into(),
            mid: String::new(),
            ts_ns: now_ns(),
        },
    )
    .await
    .unwrap();

    gateway::lvc::set_cryptomid(
        &mut conn,
        &QuoteUpdate {
            instrument_id: "BTC-USD.X".into(),
            bid_px: String::new(),
            bid_sz: String::new(),
            ask_px: String::new(),
            ask_sz: String::new(),
            mid: "65806.20".into(),
            ts_ns: now_ns(),
        },
    )
    .await
    .unwrap();

    let order_id = "capy-capture-0001".to_string();
    let resting_order = OrderUpdate {
        order_id: order_id.clone(),
        instrument_id: "BTC-USD.X".into(),
        side: "buy".into(),
        status: "accepted".into(),
        qty: "0.001".into(),
        filled_qty: "0".into(),
        avg_fill_px: String::new(),
        ts_ns: now_ns(),
    };
    gateway::lvc::set_order(&mut conn, &resting_order)
        .await
        .unwrap();
    gateway::lvc::add_order_id(&mut conn, &order_id)
        .await
        .unwrap();

    gateway::lvc::set_position(&mut conn, "AAPL.US", "10")
        .await
        .unwrap();
    gateway::lvc::set_position(&mut conn, "BTC-USD.X", "0.001")
        .await
        .unwrap();

    let (tx, _rx) = broadcast::channel(64);
    let core = spawn_mock_core_api().await;
    let mut conn_for_deltas = conn.clone();
    let ws_url = spawn_gateway(tx.clone(), conn, core).await;

    let mut req = ws_url.into_client_request().unwrap();
    req.headers_mut()
        .insert("Cookie", "session=valid-capture".parse().unwrap());
    let (mut sock, _) = tokio_tungstenite::connect_async(req)
        .await
        .expect("gateway must be running and the cookie accepted by /auth/me");

    let mut out = std::fs::File::create(&out_path).expect("create fixture file");
    let mut frames = 0usize;

    macro_rules! capture {
        () => {{
            let t = next_text(&mut sock).await;
            writeln!(out, "{t}").expect("write frame");
            frames += 1;
            println!("[{frames}] {t}");
        }};
    }

    // 1. subscribe -> snapshot: 2 quotes, 1 (resting) order, 2 positions.
    sock.send(TMsg::Text(
        r#"{"type":"subscribe","instruments":["AAPL.US","BTC-USD.X"]}"#.into(),
    ))
    .await
    .unwrap();
    capture!();

    // 2. quote.update: a fresh quote broadcast, conflated on the next tick
    // (conflate = 30ms above; wait past it before sending).
    tokio::time::sleep(Duration::from_millis(50)).await;
    tx.send(ServerMsg::Quote(QuoteUpdate {
        instrument_id: "AAPL.US".into(),
        bid_px: "231.20".into(),
        bid_sz: "2".into(),
        ask_px: "231.24".into(),
        ask_sz: "4".into(),
        mid: String::new(),
        ts_ns: now_ns(),
    }))
    .unwrap();
    capture!();

    // 3. order.update: the resting order fills. Mirrors
    // `ingest::run_orders`'s own sequence for a real `OrderEvent` — write
    // the LVC, then broadcast — with the fill values modeled on this
    // platform's own previously-verified live paper fill (BTC-USD.X 0.001 @
    // 65806.2; see MEMORY.md "Order path verified live paper").
    let filled_order = OrderUpdate {
        order_id: order_id.clone(),
        instrument_id: "BTC-USD.X".into(),
        side: "buy".into(),
        status: "filled".into(),
        qty: "0.001".into(),
        filled_qty: "0.001".into(),
        avg_fill_px: "65806.2".into(),
        ts_ns: now_ns(),
    };
    gateway::lvc::set_order(&mut conn_for_deltas, &filled_order)
        .await
        .unwrap();
    tx.send(ServerMsg::Order(filled_order)).unwrap();
    capture!();

    // 4. position.update: the fill above moves the BTC-USD.X net.
    gateway::lvc::set_position(&mut conn_for_deltas, "BTC-USD.X", "0.002")
        .await
        .unwrap();
    tx.send(ServerMsg::Position(PositionUpdate {
        instrument_id: "BTC-USD.X".into(),
        net_qty: "0.002".into(),
    }))
    .unwrap();
    capture!();

    // 5. ping -> pong.
    sock.send(TMsg::Text(r#"{"type":"ping"}"#.into()))
        .await
        .unwrap();
    capture!();

    // 6. a malformed client frame -> the real error path.
    sock.send(TMsg::Text("not valid json".into()))
        .await
        .unwrap();
    capture!();

    out.flush().expect("flush");
    println!("captured {frames} frames to {out_path}");
    assert!(frames > 0, "captured nothing");
}
