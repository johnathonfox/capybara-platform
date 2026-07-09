//! The Alpaca equities stream task: connect → authenticate → subscribe → stream
//! normalized trades onto `md.trades.v1`, reconnecting with bounded backoff and
//! re-subscribing the full demanded set on every reconnect.
//!
//! Hardening carried from the legacy harvest (LESSONS §2): the auth→subscribe
//! handshake is JSON text wrapped in a timeout so a silent upstream fails fast
//! instead of hanging; the socket is dropped before each retry (a fresh connect,
//! never a half-open reuse); backoff resets only after a clean connect; and the
//! full symbol set is re-subscribed after every reconnect.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use bus::Producer;
use contracts::registry::Registry;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::value::RawValue;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};
use tracing::{debug, info, warn};

use marketdata::alpaca::{normalize_trade, AlpacaTrade};

use crate::backoff::Backoff;
use crate::config::{demanded_symbols, FeedConfig};
use crate::protocol::{auth_message, subscribe_message};

/// How long the connect→auth→subscribe handshake may take before we give up and
/// back off, rather than hang on an un-timed read (LESSONS §2).
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

const M_TRADES: &str = "feed_trades_produced_total";
const M_UNKNOWN: &str = "feed_unknown_symbol_total";
const M_NORMALIZE_ERR: &str = "feed_normalize_errors_total";
const M_PRODUCE_ERR: &str = "feed_produce_errors_total";
const M_RECONNECTS: &str = "feed_reconnects_total";

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Run the equities feed forever: reconnect-with-backoff around a single
/// connected session. Only returns on an unrecoverable setup error (e.g. the
/// producer cannot be constructed).
pub async fn run(config: FeedConfig, registry: Arc<Registry>) -> anyhow::Result<()> {
    describe_metrics();
    let producer = Producer::connect(&config.brokers).context("connect kafka producer")?;
    let symbols = demanded_symbols(&registry);
    info!(symbol_count = symbols.len(), url = %config.ws_url, "feed handler starting");

    let mut backoff = Backoff::new();
    loop {
        match session(&config, &symbols, &registry, &producer, &mut backoff).await {
            // A clean end (server closed) still means we must reconnect.
            Ok(()) => warn!("feed session ended; reconnecting"),
            Err(err) => warn!(error = %err, "feed session failed; reconnecting"),
        }
        metrics::counter!(M_RECONNECTS).increment(1);
        let delay = backoff.next_delay();
        tokio::time::sleep(delay).await;
    }
}

/// One connected session: connect, handshake under a timeout, then stream until
/// the socket drops. The socket is a fresh connect each call — the previous one
/// is dropped (closed) before we get here, never reused half-open.
async fn session(
    config: &FeedConfig,
    symbols: &[String],
    registry: &Registry,
    producer: &Producer,
    backoff: &mut Backoff,
) -> anyhow::Result<()> {
    let (mut ws, _) = connect_async(&config.ws_url)
        .await
        .context("websocket connect")?;

    tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake(&mut ws, config, symbols))
        .await
        .context("handshake timed out")??;

    // Authenticated and subscribed — this is the "clean connect" that resets the
    // backoff, so the next drop starts again from 1s.
    backoff.reset();
    info!(
        symbol_count = symbols.len(),
        "feed authenticated and subscribed"
    );

    stream_frames(&mut ws, registry, producer).await
}

/// Send auth, then subscribe, confirming each step's server reply. Runs inside
/// the handshake timeout.
async fn handshake(ws: &mut Ws, config: &FeedConfig, symbols: &[String]) -> anyhow::Result<()> {
    // Alpaca greets with `[{"T":"success","msg":"connected"}]` before auth.
    expect_ok(&next_frame(ws).await?, "connected")?;

    ws.send(Message::Text(auth_message(
        &config.api_key,
        &config.api_secret,
    )))
    .await
    .context("send auth")?;
    expect_ok(&next_frame(ws).await?, "authenticated")?;

    ws.send(Message::Text(subscribe_message(symbols)))
        .await
        .context("send subscribe")?;
    // The subscription confirmation echoes the demanded set; we don't assert its
    // contents, only that it isn't an error frame.
    let confirm = next_frame(ws).await?;
    reject_errors(&confirm)?;
    Ok(())
}

/// The steady-state read loop: decode each text frame, produce trades, answer
/// pings, and return when the server closes so the caller reconnects.
async fn stream_frames(
    ws: &mut Ws,
    registry: &Registry,
    producer: &Producer,
) -> anyhow::Result<()> {
    while let Some(message) = ws.next().await {
        match message.context("read frame")? {
            Message::Text(text) => handle_batch(text.as_str(), registry, producer).await,
            // Answer server pings so Alpaca doesn't drop us as idle.
            Message::Ping(payload) => ws.send(Message::Pong(payload)).await.context("pong")?,
            Message::Close(frame) => {
                warn!(?frame, "server closed the stream");
                return Ok(());
            }
            _ => {}
        }
    }
    Ok(())
}

/// A batch frame is a JSON array of messages; dispatch each by its `T` tag.
async fn handle_batch(text: &str, registry: &Registry, producer: &Producer) {
    let batch: Vec<&RawValue> = match serde_json::from_str(text) {
        Ok(batch) => batch,
        Err(err) => {
            warn!(error = %err, "unparseable stream batch");
            return;
        }
    };
    for raw in batch {
        handle_one(raw, registry, producer).await;
    }
}

#[derive(Deserialize)]
struct Tag<'a> {
    #[serde(rename = "T")]
    t: &'a str,
}

async fn handle_one(raw: &RawValue, registry: &Registry, producer: &Producer) {
    let Ok(Tag { t }) = serde_json::from_str::<Tag>(raw.get()) else {
        return;
    };
    match t {
        "t" => produce_trade(raw, registry, producer).await,
        "error" => warn!(frame = raw.get(), "alpaca stream error frame"),
        // success / subscription acks and any other control frame.
        other => debug!(kind = other, "control frame"),
    }
}

async fn produce_trade(raw: &RawValue, registry: &Registry, producer: &Producer) {
    let frame: AlpacaTrade = match serde_json::from_str(raw.get()) {
        Ok(frame) => frame,
        Err(err) => {
            warn!(error = %err, "malformed trade frame");
            metrics::counter!(M_NORMALIZE_ERR).increment(1);
            return;
        }
    };
    match normalize_trade(&frame, registry, now_unix_ns()) {
        Ok(Some(trade)) => match producer.send(&trade).await {
            Ok(()) => metrics::counter!(M_TRADES).increment(1),
            Err(err) => {
                warn!(error = %err, "produce trade failed");
                metrics::counter!(M_PRODUCE_ERR).increment(1);
            }
        },
        Ok(None) => {
            debug!(symbol = frame.symbol, "unknown symbol; skipped");
            metrics::counter!(M_UNKNOWN).increment(1);
        }
        Err(err) => {
            warn!(error = %err, "normalize trade failed");
            metrics::counter!(M_NORMALIZE_ERR).increment(1);
        }
    }
}

/// Read the next text frame as a JSON array of control/data messages.
async fn next_frame(ws: &mut Ws) -> anyhow::Result<Vec<serde_json::Value>> {
    loop {
        match ws.next().await {
            Some(Ok(Message::Text(text))) => {
                return serde_json::from_str(text.as_str()).context("parse control frame")
            }
            Some(Ok(Message::Ping(payload))) => ws.send(Message::Pong(payload)).await?,
            Some(Ok(Message::Close(_))) => anyhow::bail!("closed during handshake"),
            Some(Ok(_)) => continue,
            Some(Err(err)) => return Err(err).context("read control frame"),
            None => anyhow::bail!("stream ended during handshake"),
        }
    }
}

/// Assert the first message in `batch` is a `success` with the expected `msg`.
fn expect_ok(batch: &[serde_json::Value], expected_msg: &str) -> anyhow::Result<()> {
    reject_errors(batch)?;
    let first = batch.first().context("empty control batch")?;
    let msg = first
        .get("msg")
        .and_then(|m| m.as_str())
        .unwrap_or_default();
    anyhow::ensure!(
        first.get("T").and_then(|t| t.as_str()) == Some("success") && msg == expected_msg,
        "expected success/{expected_msg}, got {first}"
    );
    Ok(())
}

/// Fail if any message in the batch is an `error` frame (e.g. auth rejected,
/// connection-limit exceeded) so the session backs off instead of proceeding.
fn reject_errors(batch: &[serde_json::Value]) -> anyhow::Result<()> {
    for message in batch {
        if message.get("T").and_then(|t| t.as_str()) == Some("error") {
            anyhow::bail!("alpaca error frame: {message}");
        }
    }
    Ok(())
}

fn now_unix_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or_default()
}

fn describe_metrics() {
    metrics::describe_counter!(M_TRADES, "normalized trades produced to md.trades.v1");
    metrics::describe_counter!(
        M_UNKNOWN,
        "trade frames skipped: venue symbol not in registry"
    );
    metrics::describe_counter!(
        M_NORMALIZE_ERR,
        "trade frames that failed to parse/normalize"
    );
    metrics::describe_counter!(M_PRODUCE_ERR, "trades that failed to produce to the bus");
    metrics::describe_counter!(M_RECONNECTS, "feed reconnect attempts");
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn expect_ok_accepts_matching_success() {
        let batch = vec![json!({"T": "success", "msg": "authenticated"})];
        assert!(expect_ok(&batch, "authenticated").is_ok());
    }

    #[test]
    fn expect_ok_rejects_wrong_message() {
        let batch = vec![json!({"T": "success", "msg": "connected"})];
        assert!(expect_ok(&batch, "authenticated").is_err());
    }

    #[test]
    fn error_frame_is_rejected() {
        let batch = vec![json!({"T": "error", "code": 402, "msg": "auth failed"})];
        assert!(reject_errors(&batch).is_err());
        assert!(expect_ok(&batch, "authenticated").is_err());
    }
}
