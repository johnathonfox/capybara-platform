//! The Alpaca trading `/stream` task (sub-project A): connect → authenticate →
//! listen → stream normalized broker order updates onto `broker.order_updates.v1`,
//! reconnecting with bounded backoff and re-listening after every reconnect.
//!
//! This is the read side of the broker relationship — a faithful mirror of
//! Alpaca's `trade_updates` order stream. Order *submission* is the write side
//! and lives in core-api (sub-project D); nothing here places orders.
//!
//! Wire format note: unlike the market-data v2 stream (JSON **text** frames),
//! the trading `/stream` speaks JSON over WebSocket **binary** frames by default
//! (Alpaca docs; confirmed against the live paper socket — a text auth frame is
//! silently ignored and the handshake times out). So every frame is sent as
//! `Message::Binary` and incoming binary frames are read as UTF-8 JSON before
//! decoding. The payload is still JSON, so `decode_order_update` and the
//! text-based capture/replay/golden path are unchanged.
//!
//! Same reconnect hardening as the equities feed (`stream.rs`, LESSONS §2): the
//! auth→listen handshake is wrapped in a timeout so a silent upstream fails fast
//! instead of hanging; the socket is dropped before each retry (a fresh connect,
//! never a half-open reuse); backoff resets only after a clean, authorized,
//! listening connect; and the full `trade_updates` subscription is re-listened
//! after every reconnect (subscriptions reset on disconnect).

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use bus::Producer;
use common::time::now_unix_ns;
use contracts::registry::Registry;
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};
use tracing::{info, warn};

use marketdata::broker_orders::{decode_order_update, OrderUpdateError};
use marketdata::capture::{CaptureWriter, CapturedFrame};

use crate::backoff::Backoff;
use crate::config::BrokerStreamConfig;

/// The `source` tag stamped on every captured frame from this feed. Distinct
/// from the equities `"alpaca"` tag so a shared capture file (and the replay
/// dispatcher) can tell order frames from market-data frames.
const CAPTURE_SOURCE: &str = "alpaca_orders";

/// The single stream this task listens to on the trading socket.
const TRADE_UPDATES: &str = "trade_updates";

/// How long the connect→auth→listen handshake may take before we give up and
/// back off, rather than hang on an un-timed read (LESSONS §2).
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

const M_UPDATES: &str = "feed_broker_updates_produced_total";
const M_UNKNOWN: &str = "feed_broker_unknown_instrument_total";
const M_MALFORMED: &str = "feed_broker_malformed_total";
const M_PRODUCE_ERR: &str = "feed_broker_produce_errors_total";
const M_RECONNECTS: &str = "feed_broker_reconnects_total";
const M_FRAMES_CAPTURED: &str = "feed_broker_frames_captured_total";
const M_AUTH_REJECTED: &str = "feed_broker_auth_rejected_total";

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// The trading `/stream` `authenticate` control message. Nested `data` shape,
/// distinct from the market-data stream's flat `auth` frame. Credentials are
/// interpolated as data and never logged.
#[derive(Serialize)]
struct Authenticate<'a> {
    action: &'a str,
    data: AuthData<'a>,
}

#[derive(Serialize)]
struct AuthData<'a> {
    key_id: &'a str,
    secret_key: &'a str,
}

/// The `listen` control message demanding the `trade_updates` stream. Re-sent
/// verbatim after every reconnect.
#[derive(Serialize)]
struct Listen<'a> {
    action: &'a str,
    data: ListenData<'a>,
}

#[derive(Serialize)]
struct ListenData<'a> {
    streams: [&'a str; 1],
}

fn authenticate_message(key: &str, secret: &str) -> String {
    serde_json::to_string(&Authenticate {
        action: "authenticate",
        data: AuthData {
            key_id: key,
            secret_key: secret,
        },
    })
    .expect("authenticate serializes")
}

fn listen_message() -> String {
    serde_json::to_string(&Listen {
        action: "listen",
        data: ListenData {
            streams: [TRADE_UPDATES],
        },
    })
    .expect("listen serializes")
}

/// Run the broker order-update feed forever: reconnect-with-backoff around a
/// single connected session. Only returns on an unrecoverable setup error (e.g.
/// the producer cannot be constructed).
pub async fn run(config: BrokerStreamConfig, registry: Arc<Registry>) -> anyhow::Result<()> {
    describe_metrics();
    let producer = Producer::connect(&config.brokers).context("connect kafka producer")?;
    info!(url = %config.ws_url, "broker order feed starting");

    let mut capture = match &config.capture_path {
        Some(path) => {
            info!(path = %path, "raw-payload capture enabled (alpaca_orders)");
            Some(CaptureWriter::create(path).context("open capture file")?)
        }
        None => None,
    };

    let mut backoff = Backoff::new();
    loop {
        match session(&config, &registry, &producer, &mut backoff, &mut capture).await {
            // A clean end (server closed) still means we must reconnect.
            Ok(()) => warn!("broker session ended; reconnecting"),
            Err(err) => warn!(error = %err, "broker session failed; reconnecting"),
        }
        metrics::counter!(M_RECONNECTS).increment(1);
        let delay = backoff.next_delay();
        tokio::time::sleep(delay).await;
    }
}

/// One connected session: connect, handshake under a timeout, then stream until
/// the socket drops. A fresh connect every call — the previous socket is dropped
/// before we get here, never reused half-open.
async fn session(
    config: &BrokerStreamConfig,
    registry: &Registry,
    producer: &Producer,
    backoff: &mut Backoff,
    capture: &mut Option<CaptureWriter>,
) -> anyhow::Result<()> {
    let (mut ws, _) = connect_async(&config.ws_url)
        .await
        .context("websocket connect")?;

    tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake(&mut ws, config, registry))
        .await
        .context("handshake timed out")??;

    // Authenticated and listening — the "clean connect" that resets the backoff,
    // so the next drop starts again from 1s.
    backoff.reset();
    info!("broker feed authenticated and listening");

    stream_frames(&mut ws, registry, producer, capture).await
}

/// Send authenticate, then listen, validating each server reply through the same
/// `decode_order_update` the steady-state loop uses. The authorization frame
/// decodes to `Ok(None)`; a rejection decodes to `Err(AuthRejected)`, which we
/// surface (and count) so the session backs off instead of proceeding blind.
async fn handshake(
    ws: &mut Ws,
    config: &BrokerStreamConfig,
    registry: &Registry,
) -> anyhow::Result<()> {
    ws.send(Message::Binary(
        authenticate_message(&config.api_key, &config.api_secret).into_bytes(),
    ))
    .await
    .context("send authenticate")?;
    // Alpaca sends nothing before we authenticate and pushes no order updates
    // before we listen, so the next frame is deterministically the authorization
    // reply — safe to read exactly one.
    let auth_reply = next_text(ws).await?;
    validate_control(&auth_reply, registry).context("authorization reply")?;

    ws.send(Message::Binary(listen_message().into_bytes()))
        .await
        .context("send listen")?;
    // Deliberately do NOT read the `listening` ack here. Once we've listened,
    // Alpaca may push a real `trade_updates` before it echoes the ack; a
    // dedicated single read would swallow that update — lost from both the bus
    // and the durable capture-tee, violating "never drop a frame" (design spec /
    // LESSONS §1). Instead we return and let `stream_frames` handle everything:
    // the ack decodes to `Ok(None)` (skipped) and any racing update is captured
    // and produced like any other.
    Ok(())
}

/// Validate the authorization reply. It decodes to `Ok(None)` when authorized
/// (an `authorization`/`listening` control frame); an `AuthRejected` is counted
/// and turned into an error so the session backs off instead of proceeding
/// blind. `Ok(Some(_))` can't occur here — Alpaca pushes no order updates before
/// we've listened — but is tolerated as "proceed" rather than dropped, for
/// safety. Only used for the auth reply; the `listening` ack and all subsequent
/// frames are handled by `stream_frames` (see `handshake`).
fn validate_control(text: &str, registry: &Registry) -> anyhow::Result<()> {
    match decode_order_update(text, registry, now_unix_ns()) {
        Ok(_) => Ok(()),
        Err(OrderUpdateError::AuthRejected(status)) => {
            metrics::counter!(M_AUTH_REJECTED).increment(1);
            anyhow::bail!("broker stream auth rejected: status {status:?}");
        }
        Err(err) => Err(err).context("unexpected handshake frame"),
    }
}

/// The steady-state read loop: capture (if enabled), decode each text frame,
/// produce updates, answer pings, and return when the server closes so the
/// caller reconnects.
async fn stream_frames(
    ws: &mut Ws,
    registry: &Registry,
    producer: &Producer,
    capture: &mut Option<CaptureWriter>,
) -> anyhow::Result<()> {
    while let Some(message) = ws.next().await {
        // The trading stream sends JSON over binary frames; tolerate text too.
        let text = match message.context("read frame")? {
            Message::Binary(bytes) => match String::from_utf8(bytes) {
                Ok(text) => text,
                Err(err) => {
                    warn!(error = %err, "non-utf8 binary frame; skipping");
                    metrics::counter!(M_MALFORMED).increment(1);
                    continue;
                }
            },
            Message::Text(text) => text.to_string(),
            // Answer server pings so Alpaca doesn't drop us as idle.
            Message::Ping(payload) => {
                ws.send(Message::Pong(payload)).await.context("pong")?;
                continue;
            }
            Message::Close(frame) => {
                warn!(?frame, "server closed the broker stream");
                return Ok(());
            }
            _ => continue,
        };

        if let Some(writer) = capture {
            let frame = CapturedFrame {
                source: CAPTURE_SOURCE.to_string(),
                ts_recv_ns: now_unix_ns(),
                payload: text.clone(),
            };
            match writer.write_frame(&frame) {
                Ok(()) => metrics::counter!(M_FRAMES_CAPTURED).increment(1),
                Err(err) => warn!(error = %err, "capture write failed"),
            }
        }
        handle_frame(&text, registry, producer).await;
    }
    Ok(())
}

/// Decode one text frame through the shared normalizer and produce the result.
/// Control frames (`authorization`/`listening`) decode to `Ok(None)` and are
/// skipped. Every `trade_updates` frame produces exactly one update — including
/// unknown-symbol updates (counted, still produced, since an order's state
/// matters even for an unlisted symbol). A malformed frame is counted, not
/// fatal; the loop continues.
async fn handle_frame(text: &str, registry: &Registry, producer: &Producer) {
    let update = match decode_order_update(text, registry, now_unix_ns()) {
        Ok(Some(update)) => update,
        Ok(None) => return,
        Err(err) => {
            warn!(error = %err, "broker frame decode error");
            metrics::counter!(M_MALFORMED).increment(1);
            return;
        }
    };
    // An update whose venue symbol didn't resolve is still forwarded, but flag it
    // so an unmapped symbol is visible rather than silently mis-keyed.
    if update.instrument_id.is_empty() && !update.venue_symbol.is_empty() {
        warn!(venue_symbol = %update.venue_symbol, "broker update for unknown instrument");
        metrics::counter!(M_UNKNOWN).increment(1);
    }
    match producer.send(&update).await {
        Ok(()) => metrics::counter!(M_UPDATES).increment(1),
        Err(err) => {
            warn!(error = %err, "produce broker update failed");
            metrics::counter!(M_PRODUCE_ERR).increment(1);
        }
    }
}

/// Read the next frame as raw JSON text, answering pings and failing on a close
/// or stream end. The trading `/stream` sends single JSON objects (not arrays)
/// over binary frames, so decode UTF-8 bytes here; tolerate text frames too.
async fn next_text(ws: &mut Ws) -> anyhow::Result<String> {
    loop {
        match ws.next().await {
            Some(Ok(Message::Binary(bytes))) => {
                return String::from_utf8(bytes).context("handshake frame not utf-8 json")
            }
            Some(Ok(Message::Text(text))) => return Ok(text.to_string()),
            Some(Ok(Message::Ping(payload))) => ws.send(Message::Pong(payload)).await?,
            Some(Ok(Message::Close(_))) => anyhow::bail!("closed during handshake"),
            Some(Ok(_)) => continue,
            Some(Err(err)) => return Err(err).context("read control frame"),
            None => anyhow::bail!("stream ended during handshake"),
        }
    }
}

fn describe_metrics() {
    metrics::describe_counter!(
        M_UPDATES,
        "normalized broker order updates produced to broker.order_updates.v1"
    );
    metrics::describe_counter!(
        M_UNKNOWN,
        "broker updates whose venue symbol wasn't in the registry (still produced)"
    );
    metrics::describe_counter!(M_MALFORMED, "broker frames that failed to decode");
    metrics::describe_counter!(
        M_PRODUCE_ERR,
        "broker updates that failed to produce to the bus"
    );
    metrics::describe_counter!(M_RECONNECTS, "broker feed reconnect attempts");
    metrics::describe_counter!(
        M_FRAMES_CAPTURED,
        "raw broker text frames written to the capture file"
    );
    metrics::describe_counter!(M_AUTH_REJECTED, "broker stream auth rejections");
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn authenticate_message_has_nested_data_shape() {
        let v: Value = serde_json::from_str(&authenticate_message("KID", "SECRET")).unwrap();
        assert_eq!(v["action"], "authenticate");
        assert_eq!(v["data"]["key_id"], "KID");
        assert_eq!(v["data"]["secret_key"], "SECRET");
    }

    #[test]
    fn listen_message_demands_trade_updates() {
        let v: Value = serde_json::from_str(&listen_message()).unwrap();
        assert_eq!(v["action"], "listen");
        assert_eq!(v["data"]["streams"], serde_json::json!(["trade_updates"]));
    }

    #[test]
    fn validate_control_accepts_authorized_frame() {
        let registry = Registry::load_default().unwrap();
        let authorized = r#"{"stream":"authorization","data":{"status":"authorized"}}"#;
        assert!(validate_control(authorized, &registry).is_ok());
    }

    #[test]
    fn validate_control_rejects_unauthorized_frame() {
        let registry = Registry::load_default().unwrap();
        let unauthorized = r#"{"stream":"authorization","data":{"status":"unauthorized"}}"#;
        assert!(validate_control(unauthorized, &registry).is_err());
    }
}
