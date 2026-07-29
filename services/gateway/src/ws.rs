//! The client websocket. Upgrade is gated on core-api /auth/me. After upgrade:
//! a receive loop parses subscribe/ping; a send task streams a snapshot on each
//! subscribe, conflated quotes on a tick, and orders/positions immediately.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::{broadcast, Mutex};

use crate::conflate::Conflator;
use crate::events::{ClientMsg, ServerMsg};
use crate::ingest::Broadcast;
use crate::lvc::Conn;
use crate::{auth, snapshot};

#[derive(Clone)]
pub struct WsState {
    pub conn: Conn,
    pub tx: Broadcast,
    pub http: reqwest::Client,
    pub core_api_url: String,
    pub conflate: Duration,
    pub max_instruments: usize,
}

pub fn ws_route(state: WsState) -> Router {
    Router::new().route("/ws", get(upgrade)).with_state(state)
}

async fn upgrade(ws: WebSocketUpgrade, headers: HeaderMap, State(st): State<WsState>) -> Response {
    let cookie = headers
        .get(axum::http::header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !auth::authenticate(&st.http, &st.core_api_url, cookie).await {
        return (StatusCode::UNAUTHORIZED, "unauthenticated").into_response();
    }
    ws.on_upgrade(move |socket| handle(socket, st))
}

async fn handle(socket: WebSocket, st: WsState) {
    let (sender, mut receiver) = socket.split();
    let sender = Arc::new(Mutex::new(sender));
    // Subscription set shared between the receive loop (writes) and send task (reads).
    let subs: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));

    // Send task: conflated quotes on a tick + immediate order/position. Snapshots
    // are sent from the receive loop on subscribe.
    let send_task = {
        let sender = sender.clone();
        let subs = subs.clone();
        let mut rx = st.tx.subscribe();
        let conflate = st.conflate;
        let conn = st.conn.clone();
        tokio::spawn(async move {
            let mut conflator = Conflator::new();
            let mut tick = tokio::time::interval(conflate);
            loop {
                tokio::select! {
                    _ = tick.tick() => {
                        let drained = conflator.drain();
                        if !drained.is_empty() {
                            let subbed = subs.lock().await;
                            let mut s = sender.lock().await;
                            for q in drained {
                                if subbed.contains(&q.instrument_id)
                                    && send(&mut s, ServerMsg::Quote(q)).await.is_err() {
                                    return;
                                }
                            }
                        }
                    }
                    msg = rx.recv() => {
                        match msg {
                            Ok(ServerMsg::Quote(q)) => {
                                if subs.lock().await.contains(&q.instrument_id) { conflator.offer(q); }
                            }
                            // Account state is NEVER filtered by the quote
                            // subscription set (spec finding I1). Orders and
                            // positions are account-level facts on one broker
                            // account (CLAUDE.md principle #9), and
                            // `snapshot::build` already sends all of them —
                            // gating the deltas on `subs` meant a resting
                            // order on an unsubscribed instrument showed as
                            // `accepted` in the snapshot and then never
                            // updated, so the operator believed an order was
                            // live that had already filled.
                            //
                            // This arm takes only `sender`. Anything that
                            // needs both locks must take `subs` first — see
                            // the tick arm above and the subscribe arm below.
                            Ok(m @ (ServerMsg::Order(_) | ServerMsg::Position(_))) => {
                                let mut s = sender.lock().await;
                                if send(&mut s, m).await.is_err() { return; }
                            }
                            Ok(_) => {}
                            // Conflated-drop-to-latest is correct for a
                            // quote: a missed one is resent on the next
                            // tick. It is WRONG for orders/positions, which
                            // are never resent — since this arm routes ALL
                            // account-state deltas unfiltered (spec finding
                            // I1), a `Lagged` here can mean a dropped
                            // terminal order.update, leaving the client
                            // showing `accepted` for an order that already
                            // filled (spec finding I2's harm, through this
                            // door instead). The window: while this task is
                            // parked on `sender.lock()` mid-subscribe it is
                            // not polling `rx.recv()`, and BROADCAST_CAP
                            // (main.rs) is finite.
                            //
                            // Fix: never silently continue. Force a full
                            // resync from the LVC over the same
                            // snapshot-build-and-send path the Subscribe arm
                            // uses, so order/position state is rebuilt from
                            // source-of-truth rather than left stale.
                            //
                            // LOCK ORDER: `subs` then `sender`, identical to
                            // the Subscribe arm and the tick arm above —
                            // cannot deadlock against either. Held across
                            // read-subs -> build -> send, same as Subscribe
                            // (spec finding I2): the resync must not race a
                            // delta landing mid-build.
                            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                                tracing::warn!(
                                    skipped,
                                    "ws broadcast receiver lagged; order/position updates may \
                                     have been dropped, forcing snapshot resync from LVC"
                                );
                                metrics::counter!("gateway_ws_lagged_total").increment(1);
                                let set = subs.lock().await;
                                let instruments: Vec<String> = set.iter().cloned().collect();
                                let mut s = sender.lock().await;
                                let snap = {
                                    let mut c = conn.clone();
                                    snapshot::build(&mut c, &instruments).await
                                };
                                if send(&mut s, snap).await.is_err() {
                                    return;
                                }
                            }
                            Err(broadcast::error::RecvError::Closed) => return,
                        }
                    }
                }
            }
        })
    };

    // Receive loop: parse client frames.
    while let Some(Ok(msg)) = receiver.next().await {
        let text = match msg {
            Message::Text(t) => t.to_string(),
            Message::Close(_) => break,
            _ => continue,
        };
        match serde_json::from_str::<ClientMsg>(&text) {
            Ok(ClientMsg::Subscribe { mut instruments }) => {
                instruments.truncate(st.max_instruments);
                // LOCK ORDER: `subs` then `sender`, ALWAYS — the send task's
                // tick arm takes them in that order, and inverting them here
                // deadlocks the connection.
                //
                // Both are held across clear-subs -> build -> send so the
                // whole sequence is serialized against the send task (spec
                // finding I2). Previously the snapshot was built — an async
                // Redis round-trip — with neither lock held, so a newer
                // order.update could be delivered first and then be
                // overwritten client-side by a snapshot assembled from older
                // Redis state.
                //
                // Cost: quote conflation and account-state delivery stall for
                // the duration of `snapshot::build`, which is N sequential
                // Redis GETs over the unbounded `lvc:orders` set. That set is
                // a known scaling problem (spec Risks) and is not fixed here;
                // it is bounded work on a single-operator book.
                let mut set = subs.lock().await;
                let mut s = sender.lock().await;
                set.clear();
                set.extend(instruments.iter().cloned());
                let snap = {
                    let mut conn = st.conn.clone();
                    snapshot::build(&mut conn, &instruments).await
                };
                if send(&mut s, snap).await.is_err() {
                    break;
                }
            }
            Ok(ClientMsg::Ping) => {
                let mut s = sender.lock().await;
                if send(&mut s, ServerMsg::Pong).await.is_err() {
                    break;
                }
            }
            Err(_) => {
                let mut s = sender.lock().await;
                let _ = send(
                    &mut s,
                    ServerMsg::Error {
                        message: "bad frame".into(),
                    },
                )
                .await;
            }
        }
    }

    send_task.abort();
}

async fn send(sink: &mut SplitSink<WebSocket, Message>, msg: ServerMsg) -> Result<(), ()> {
    let text = serde_json::to_string(&msg).map_err(|_| ())?;
    sink.send(Message::Text(text.into())).await.map_err(|_| ())
}
