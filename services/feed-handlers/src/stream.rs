//! The Alpaca equities stream task: connect → authenticate → subscribe → stream
//! normalized trades onto `md.trades.v1`, reconnecting with bounded backoff and
//! re-subscribing the full demanded set on every reconnect.
//!
//! Hardening carried from the legacy harvest (LESSONS §2): the auth→subscribe
//! handshake is JSON text wrapped in a timeout so a silent upstream fails fast
//! instead of hanging; the socket is dropped before each retry (a fresh connect,
//! never a half-open reuse); backoff resets only after a clean connect; and the
//! full symbol set is re-subscribed after every reconnect.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use bus::Producer;
use common::time::now_unix_ns;
use contracts::proto::market::Source;
use contracts::registry::Registry;
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};
use tracing::{info, warn};

use marketdata::alpaca::decode_trade_batch;
use marketdata::capture::{CaptureWriter, CapturedFrame};

use crate::backfill::{describe_backfill_metrics, update_last_ts, RestBackfiller};
use crate::backoff::Backoff;
use crate::config::{demanded_symbols, FeedConfig};
use crate::protocol::{auth_message, subscribe_message};

/// The `source` tag stamped on every captured frame from this feed, and the
/// registry venue key equity symbols resolve against.
const CAPTURE_SOURCE: &str = "alpaca";

/// How long the connect→auth→subscribe handshake may take before we give up and
/// back off, rather than hang on an un-timed read (LESSONS §2).
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

const M_TRADES: &str = "feed_trades_produced_total";
const M_UNKNOWN: &str = "feed_unknown_symbol_total";
const M_NORMALIZE_ERR: &str = "feed_normalize_errors_total";
const M_PRODUCE_ERR: &str = "feed_produce_errors_total";
const M_RECONNECTS: &str = "feed_reconnects_total";
const M_FRAMES_CAPTURED: &str = "feed_frames_captured_total";
const M_ERROR_FRAMES: &str = "feed_stream_error_frames_total";

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// The parameters one streaming session needs, independent of which Alpaca
/// feed (equities SIP/IEX or crypto) produced them. Lets the equity and crypto
/// feeds share one hardened reconnect loop (`run_stream`).
pub struct StreamParams {
    pub ws_url: String,
    pub api_key: String,
    pub api_secret: String,
    pub brokers: String,
    pub capture_path: Option<String>,
    /// Tag written into each captured frame's `source` field. Purely
    /// provenance for the capture file — trade *resolution* uses the registry
    /// `alpaca` venue key inside `decode_trade_batch`, not this value.
    pub capture_source: String,
    /// The `contracts::proto::market::Source` (as `i32`) stamped onto every
    /// `Trade` this session decodes — `Source::AlpacaSip` for the equity feed,
    /// `Source::AlpacaCrypto` for the crypto feed. Passed straight through to
    /// `decode_trade_batch`.
    pub source: i32,
    pub symbols: Vec<String>,
}

/// Run one Alpaca stream forever: reconnect-with-backoff around a single
/// connected session, re-subscribing the full demanded set each time. An
/// optional `backfiller` fills the disconnect window after a session ends
/// (equities only today; the crypto feed passes `None`).
pub async fn run_stream(
    params: StreamParams,
    registry: Arc<Registry>,
    mut backfiller: Option<RestBackfiller>,
) -> anyhow::Result<()> {
    describe_metrics();
    describe_backfill_metrics();
    let producer = Producer::connect(&params.brokers).context("connect kafka producer")?;
    info!(symbol_count = params.symbols.len(), url = %params.ws_url, "feed handler starting");

    let mut capture = match &params.capture_path {
        Some(path) => {
            info!(path = %path, "raw-payload capture enabled");
            Some(CaptureWriter::create(path).context("open capture file")?)
        }
        None => None,
    };

    // instrument_id -> max ts_event_ns seen while streaming. Drives the
    // disconnect-window backfill below: on the default path (backfill
    // disabled) this is populated but never read, so behavior is unchanged.
    let mut last_ts: HashMap<String, i64> = HashMap::new();

    let mut backoff = Backoff::new();
    loop {
        match session(
            &params,
            &registry,
            &producer,
            &mut backoff,
            &mut capture,
            &mut last_ts,
        )
        .await
        {
            // A clean end (server closed) still means we must reconnect.
            Ok(()) => warn!("feed session ended; reconnecting"),
            Err(err) => warn!(error = %err, "feed session failed; reconnecting"),
        }
        metrics::counter!(M_RECONNECTS).increment(1);

        if let Some(backfiller) = backfiller.as_mut() {
            backfill_gaps(backfiller, &params.symbols, &registry, &producer, &last_ts).await;
        }

        tokio::time::sleep(backoff.next_delay()).await;
    }
}

/// The equities entry point (unchanged behavior): build `StreamParams` from the
/// equity `FeedConfig`, wire the REST backfiller when enabled, and run.
pub async fn run(config: FeedConfig, registry: Arc<Registry>) -> anyhow::Result<()> {
    let backfiller = config.backfill_enabled.then(|| {
        info!("REST gap backfill enabled");
        RestBackfiller::new(
            config.rest_base_url.clone(),
            config.api_key.clone(),
            config.api_secret.clone(),
            Duration::from_millis(config.rest_min_interval_ms),
        )
    });
    let params = StreamParams {
        ws_url: config.ws_url,
        api_key: config.api_key,
        api_secret: config.api_secret,
        brokers: config.brokers,
        capture_path: config.capture_path,
        capture_source: CAPTURE_SOURCE.to_string(),
        source: Source::AlpacaSip as i32,
        symbols: demanded_symbols(&registry),
    };
    run_stream(params, registry, backfiller).await
}

/// After a session ends and before reconnecting, fetch `(last_ts, now]` per
/// demanded symbol that has a tracked watermark and produce the results onto
/// `md.trades.v1`. A symbol with no watermark yet (no trade seen since the
/// process started) is skipped — there's no window to backfill. One symbol's
/// failure is logged and does not block the others.
async fn backfill_gaps(
    backfiller: &mut RestBackfiller,
    symbols: &[String],
    registry: &Registry,
    producer: &Producer,
    last_ts: &HashMap<String, i64>,
) {
    let now_ns = now_unix_ns();
    for symbol in symbols {
        let Some(instrument_id) = registry.resolve(CAPTURE_SOURCE, symbol) else {
            continue;
        };
        let Some(&start_ns) = last_ts.get(instrument_id) else {
            continue;
        };
        match backfiller
            .backfill_symbol(symbol, start_ns, now_ns, registry, producer)
            .await
        {
            Ok(count) => info!(symbol = %symbol, trades = count, "REST backfill complete"),
            Err(err) => warn!(symbol = %symbol, error = %err, "REST backfill failed"),
        }
    }
}

/// One connected session: connect, handshake under a timeout, then stream until
/// the socket drops. The socket is a fresh connect each call — the previous one
/// is dropped (closed) before we get here, never reused half-open.
async fn session(
    params: &StreamParams,
    registry: &Registry,
    producer: &Producer,
    backoff: &mut Backoff,
    capture: &mut Option<CaptureWriter>,
    last_ts: &mut HashMap<String, i64>,
) -> anyhow::Result<()> {
    let (mut ws, _) = connect_async(&params.ws_url)
        .await
        .context("websocket connect")?;

    tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake(&mut ws, params))
        .await
        .context("handshake timed out")??;

    // Authenticated and subscribed — this is the "clean connect" that resets the
    // backoff, so the next drop starts again from 1s.
    backoff.reset();
    info!(
        symbol_count = params.symbols.len(),
        "feed authenticated and subscribed"
    );

    stream_frames(
        &mut ws,
        registry,
        producer,
        capture,
        &params.capture_source,
        params.source,
        last_ts,
    )
    .await
}

/// Send auth, then subscribe, confirming each step's server reply. Runs inside
/// the handshake timeout.
async fn handshake(ws: &mut Ws, params: &StreamParams) -> anyhow::Result<()> {
    // Alpaca greets with `[{"T":"success","msg":"connected"}]` before auth.
    expect_ok(&next_frame(ws).await?, "connected")?;

    ws.send(Message::Text(auth_message(
        &params.api_key,
        &params.api_secret,
    )))
    .await
    .context("send auth")?;
    expect_ok(&next_frame(ws).await?, "authenticated")?;

    ws.send(Message::Text(subscribe_message(&params.symbols)))
        .await
        .context("send subscribe")?;
    // The subscription confirmation echoes the demanded set; we don't assert its
    // contents, only that it isn't an error frame.
    let confirm = next_frame(ws).await?;
    reject_errors(&confirm)?;
    Ok(())
}

/// The steady-state read loop: capture (if enabled), decode each text frame,
/// produce trades, answer pings, and return when the server closes so the
/// caller reconnects.
async fn stream_frames(
    ws: &mut Ws,
    registry: &Registry,
    producer: &Producer,
    capture: &mut Option<CaptureWriter>,
    capture_source: &str,
    source: i32,
    last_ts: &mut HashMap<String, i64>,
) -> anyhow::Result<()> {
    while let Some(message) = ws.next().await {
        match message.context("read frame")? {
            Message::Text(text) => {
                if let Some(writer) = capture {
                    let frame = CapturedFrame {
                        source: capture_source.to_string(),
                        ts_recv_ns: now_unix_ns(),
                        payload: text.to_string(),
                    };
                    match writer.write_frame(&frame) {
                        Ok(()) => metrics::counter!(M_FRAMES_CAPTURED).increment(1),
                        Err(err) => warn!(error = %err, "capture write failed"),
                    }
                }
                handle_batch(text.as_str(), registry, producer, source, last_ts).await
            }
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

/// Decode a batch through the shared normalizer, produce each trade, and fold
/// the decode counts into the existing unknown/malformed metrics. Every
/// decoded trade updates `last_ts` (the disconnect-window watermark) whether
/// or not it goes on to produce successfully — the watermark reflects what
/// the feed handler has SEEN, not what's confirmed on the bus.
async fn handle_batch(
    text: &str,
    registry: &Registry,
    producer: &Producer,
    source: i32,
    last_ts: &mut HashMap<String, i64>,
) {
    let decoded = decode_trade_batch(text, registry, now_unix_ns(), source);
    if decoded.unknown > 0 {
        metrics::counter!(M_UNKNOWN).increment(decoded.unknown);
    }
    if decoded.malformed > 0 {
        warn!(
            count = decoded.malformed,
            "unparseable/malformed frames in batch"
        );
        metrics::counter!(M_NORMALIZE_ERR).increment(decoded.malformed);
    }
    for err in &decoded.errors {
        warn!(frame = %err, "alpaca stream error frame");
        metrics::counter!(M_ERROR_FRAMES).increment(1);
    }
    for trade in decoded.trades {
        update_last_ts(last_ts, &trade.instrument_id, trade.ts_event_ns);
        match producer.send(&trade).await {
            Ok(()) => metrics::counter!(M_TRADES).increment(1),
            Err(err) => {
                warn!(error = %err, "produce trade failed");
                metrics::counter!(M_PRODUCE_ERR).increment(1);
            }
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
    metrics::describe_counter!(
        M_FRAMES_CAPTURED,
        "raw vendor text frames written to the capture file"
    );
    metrics::describe_counter!(
        M_ERROR_FRAMES,
        "in-stream alpaca error frames (e.g. connection limit exceeded)"
    );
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
