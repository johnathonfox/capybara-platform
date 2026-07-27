//! Thin `web-sys`/`gloo-net` socket shell: opens the browser→gateway
//! WebSocket, drives the pure [`protocol`](super::protocol) layer, and
//! exposes the live state as Dioxus signals. All protocol decisions (parse,
//! fold, backoff, the subscribe frame) live in `protocol.rs` — this file
//! only wires I/O to it. Not unit-tested (I/O shell); exercised live in
//! Task 6.

use dioxus::prelude::*;
use futures_util::{SinkExt, StreamExt};
use gloo_net::websocket::{futures::WebSocket, Message};

use super::protocol::{backoff_delay_ms, fold, subscribe_json, MarketState, ServerMsg, Status};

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
    let (mut write, mut read) = ws.split();

    if write
        .send(Message::Text(subscribe_json(instruments)))
        .await
        .is_err()
    {
        return false;
    }
    status.set(Status::Open);

    while let Some(msg) = read.next().await {
        let Ok(Message::Text(text)) = msg else {
            // Binary frame or transport error: drop and keep reading (an
            // error result ends the stream on its own next poll).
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
