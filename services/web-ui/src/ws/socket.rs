//! Thin `web-sys`/`gloo-net` socket shell: opens the browser→gateway
//! WebSocket, drives the pure [`protocol`](super::protocol) layer, and
//! exposes the live state as Dioxus signals. All protocol decisions (parse,
//! fold, backoff, the subscribe frame, the ping frame) live in
//! `protocol.rs` — this file only wires I/O to it. Not unit-tested (I/O
//! shell); exercised live in Task 6.
//!
//! This file's `web/src/...` citation below points at the legacy React app,
//! deleted in SP5; its last state is preserved at commit `be6220a`.

use dioxus::prelude::*;
use futures_util::{stream, SinkExt, StreamExt};
use gloo_net::websocket::{futures::WebSocket, Message};
use gloo_timers::future::IntervalStream;

use super::protocol::{
    backoff_delay_ms, fold, ping_json, subscribe_json, MarketState, ServerMsg, Status,
};

/// How often the client sends a keepalive `ping` frame while a connection is
/// open. Matches React's `GatewayClient` default (`web/src/ws/GatewayClient.ts:33`)
/// — the gateway imposes no idle timeout today, but any intermediary between
/// the browser and the gateway (an ingress, a load balancer, a corporate
/// proxy) may have one, and there is no reason to deviate from the value
/// React already ran with in production.
const PING_INTERVAL_MS: u32 = 20_000;

/// Connects to the gateway `/ws` endpoint (same-origin, protocol matching
/// the page) and keeps `MarketState`/`Status` signals live for the
/// component's lifetime: subscribes to `instruments` on open, folds every
/// `quote.update`/`snapshot` frame into state, and reconnects with backoff
/// on drop or error. Malformed frames are dropped, never panicked on.
pub fn use_gateway(instruments: Vec<String>) -> (Signal<MarketState>, Signal<Status>) {
    let market = use_signal(MarketState::default);
    let status = use_signal(|| Status::Connecting);

    use_hook(|| {
        let mut market = market;
        let mut status = status;
        spawn(async move {
            let mut attempt: u32 = 0;
            loop {
                status.set(if attempt == 0 {
                    Status::Connecting
                } else {
                    Status::Reconnecting
                });

                if run_connection(&instruments, &mut market, &mut status).await {
                    // Clean loop exit (socket closed/errored) — reset the
                    // attempt counter only on a prior successful open so a
                    // string of pre-open failures still backs off.
                    attempt = 0;
                }

                status.set(Status::Reconnecting);
                let delay_ms = backoff_delay_ms(attempt);
                attempt = attempt.saturating_add(1);
                gloo_timers::future::TimeoutFuture::new(delay_ms as u32).await;
            }
        });
    });

    (market, status)
}

/// Opens one WebSocket connection, subscribes, and reads frames until the
/// socket closes or errors. Returns `true` if the connection ever reached
/// `Open` (so the caller can decide whether to reset backoff).
async fn run_connection(
    instruments: &[String],
    market: &mut Signal<MarketState>,
    status: &mut Signal<Status>,
) -> bool {
    // No `window` (should never happen on the browser main thread) -> treat as a
    // failed connection so the caller's backoff loop retries, never a panic.
    let Some(url) = gateway_ws_url() else {
        return false;
    };
    let ws = match WebSocket::open(&url) {
        Ok(ws) => ws,
        Err(_) => return false,
    };
    let (mut write, read) = ws.split();

    if write
        .send(Message::Text(subscribe_json(instruments)))
        .await
        .is_err()
    {
        return false;
    }
    status.set(Status::Open);

    // Interleave incoming frames with a 20s ping tick so the connection
    // stays alive through the read loop's single `.await` point, without a
    // second task fighting this one for `write`. Both arms fold into the
    // same `SocketEvent` so `stream::select` can round-robin them; after one
    // side completes the other is polled exclusively (the ticker never
    // completes on its own, so in practice this only matters for `read`
    // ending the whole loop).
    enum SocketEvent {
        Frame(Result<Message, gloo_net::websocket::WebSocketError>),
        Ping,
    }
    let frames = read.map(SocketEvent::Frame);
    let ticks = IntervalStream::new(PING_INTERVAL_MS).map(|_| SocketEvent::Ping);
    let events = stream::select(frames, ticks);
    futures_util::pin_mut!(events);

    while let Some(event) = events.next().await {
        match event {
            SocketEvent::Frame(msg) => {
                let Ok(Message::Text(text)) = msg else {
                    // Binary frame or transport error: drop and keep reading
                    // (an error result ends the stream on its own next
                    // poll).
                    if msg.is_err() {
                        break;
                    }
                    continue;
                };
                if let Ok(parsed) = serde_json::from_str::<ServerMsg>(&text) {
                    let next = fold(market.read().clone(), parsed);
                    market.set(next);
                }
                // Malformed frame: dropped silently, never panics.
            }
            SocketEvent::Ping => {
                if write.send(Message::Text(ping_json())).await.is_err() {
                    break;
                }
            }
        }
    }

    true
}

/// Same-origin gateway WS URL: `ws(s)://{host}/ws`, protocol matching the
/// page (`https:` -> `wss:`, else `ws:`).
fn gateway_ws_url() -> Option<String> {
    let location = web_sys::window()?.location();
    let scheme = if location.protocol().unwrap_or_default() == "https:" {
        "wss"
    } else {
        "ws"
    };
    let host = location.host().unwrap_or_default();
    Some(format!("{scheme}://{host}/ws"))
}
