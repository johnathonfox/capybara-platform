//! Thin `web-sys`/`gloo-net` socket shell: opens the browser→gateway
//! WebSocket and hands it to [`super::driver`], which owns the connection
//! lifecycle. All protocol decisions (parse, fold, backoff, the subscribe
//! frame, the ping frame) live in `protocol.rs`; all *lifecycle* decisions
//! (subscribe-on-open ordering, keepalive, and how the loop terminates) live
//! in `driver.rs`.
//!
//! **This file is deliberately almost empty of logic.** It is `web`-gated, so
//! nothing in it can be unit-tested on the host — which is exactly how the
//! connection lifecycle came to have no test in any language once `web/` was
//! deleted (T-BL4). Everything worth testing now lives one module over. Keep
//! it that way: code added here is code that cannot be tested.
//!
//! This file's `web/src/...` citation below points at the legacy React app,
//! deleted in SP5; its last state is preserved at commit `be6220a`.

use dioxus::prelude::*;
use futures_util::{SinkExt, StreamExt};
use gloo_net::websocket::{futures::WebSocket, Message, WebSocketError};
use gloo_timers::future::IntervalStream;

use super::driver::{self, Incoming};
use super::protocol::{backoff_delay_ms, should_recheck_session, MarketState, Status};

/// How often the client sends a keepalive `ping` frame while a connection is
/// open. Matches React's `GatewayClient` default (`web/src/ws/GatewayClient.ts:33`)
/// — the gateway imposes no idle timeout today, but any intermediary between
/// the browser and the gateway (an ingress, a load balancer, a corporate
/// proxy) may have one, and there is no reason to deviate from the value
/// React already ran with in production.
const PING_INTERVAL_MS: u32 = 20_000;

/// Connects to the gateway `/ws` endpoint (same-origin, protocol matching the
/// page) and keeps `MarketState`/`Status` signals live for the component's
/// lifetime: subscribes to `instruments` on open, folds every
/// `quote.update`/`snapshot` frame into state, and reconnects with backoff on
/// drop or error. Malformed frames are dropped, never panicked on.
pub fn use_gateway(instruments: Vec<String>) -> (Signal<MarketState>, Signal<Status>) {
    let market = use_signal(MarketState::default);
    let status = use_signal(|| Status::Connecting);

    use_hook(|| {
        let mut market = market;
        let mut status = status;
        spawn(async move {
            let mut attempt: u32 = 0;
            let mut failed_opens: u32 = 0;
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
                    failed_opens = 0;
                } else {
                    failed_opens = failed_opens.saturating_add(1);
                    // Gap #52: the gateway 401s an upgrade without a session,
                    // and from here that is indistinguishable from "down".
                    // Ask core-api; if nobody is signed in, stop and say so.
                    if should_recheck_session(failed_opens)
                        && matches!(crate::api::current_user().await, Ok(None))
                    {
                        status.set(Status::SignedOut);
                        return;
                    }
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

/// Opens one WebSocket and adapts it to [`driver::drive`]'s WASM-free bounds.
/// Returns whether the connection ever reached `Open`, which is what the
/// caller's backoff decision keys off.
///
/// The translation *is* the entire body: gloo's `Message` becomes
/// [`Incoming`], a `String` sink becomes a `Message` sink, and the timer
/// becomes a unit-tick stream. No lifecycle decision is made here.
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
    let (write, read) = ws.split();

    let write =
        write.with(|text: String| async move { Ok::<_, WebSocketError>(Message::Text(text)) });
    futures_util::pin_mut!(write);

    let read = read.map(|msg| match msg {
        Ok(Message::Text(text)) => Incoming::Text(text),
        Ok(Message::Bytes(_)) => Incoming::Other,
        Err(_) => Incoming::Error,
    });
    let ticks = IntervalStream::new(PING_INTERVAL_MS).map(|_| ());

    let initial = market.read().clone();
    driver::drive(
        instruments,
        &mut write,
        read,
        ticks,
        initial,
        &mut |s| status.set(s),
        &mut |m| market.set(m),
    )
    .await
    .reached_open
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
