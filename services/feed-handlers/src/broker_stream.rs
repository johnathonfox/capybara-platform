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
use tracing::{info, warn};

use marketdata::broker_orders::decode_order_update;
use marketdata::capture::{CaptureWriter, CapturedFrame};

use crate::backoff::Backoff;
use crate::config::BrokerStreamConfig;

/// The `source` tag stamped on every captured frame from this feed. Distinct
/// from the equities `"alpaca"` tag so a shared capture file (and the replay
/// dispatcher) can tell order frames from market-data frames.
const CAPTURE_SOURCE: &str = "alpaca_orders";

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
    // Connect + authenticate + listen, under the same handshake timeout as
    // before: a silent upstream must fail fast rather than hang a task that
    // looks alive. The SDK's own auto-reconnect is deliberately LEFT OFF —
    // this loop owns reconnection, because it is what resets the backoff only
    // after a *clean* connect and what counts reconnects for the metric.
    let mut stream = tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
        let creds = alpaca_rs_client::rest::Credentials::Key {
            key_id: config.api_key.clone(),
            secret_key: config.api_secret.clone(),
        };
        let mut s =
            alpaca_rs_client::stream::trading::TradingStream::connect(&config.ws_url, &creds)
                .await
                .context("websocket connect/authenticate")?;
        s.listen_trade_updates().await.context("listen")?;
        Ok::<_, anyhow::Error>(s)
    })
    .await
    .context("handshake timed out")??;

    // Authenticated and listening — the "clean connect" that resets the backoff,
    // so the next drop starts again from 1s.
    backoff.reset();
    info!("broker feed authenticated and listening");

    stream_frames(&mut stream, registry, producer, capture).await
}

/// The steady-state read loop: capture (if enabled), decode each text frame,
/// produce updates, answer pings, and return when the server closes so the
/// caller reconnects.
async fn stream_frames(
    stream: &mut alpaca_rs_client::stream::trading::TradingStream,
    registry: &Registry,
    producer: &Producer,
    capture: &mut Option<CaptureWriter>,
) -> anyhow::Result<()> {
    // `next_with_raw` rather than `next`: the capture must record what the
    // VENDOR sent, not a re-serialization of the parsed struct. Re-serializing
    // drops every field the SDK does not model, and a fixture built that way
    // stays green while the real frame fails — the exact trap the legacy
    // system's fabricated fixtures fell into.
    while let Some((_event, raw)) = stream.next_with_raw().await.context("read frame")? {
        if let Some(writer) = capture {
            let frame = CapturedFrame {
                source: CAPTURE_SOURCE.to_string(),
                ts_recv_ns: now_unix_ns(),
                payload: raw.clone(),
            };
            match writer.write_frame(&frame) {
                Ok(()) => metrics::counter!(M_FRAMES_CAPTURED).increment(1),
                Err(err) => warn!(error = %err, "capture write failed"),
            }
        }
        // Decoding stays OURS. `decode_order_update` normalizes into the
        // platform's proto and SYNTHESIZES the idempotency key that
        // `trade_updates` cannot be trusted to carry; the SDK's typed view has
        // no notion of either. Only the transport changed here.
        handle_frame(&raw, registry, producer).await;
    }
    warn!("server closed the broker stream");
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
