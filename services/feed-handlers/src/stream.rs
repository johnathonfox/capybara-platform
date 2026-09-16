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
use contracts::registry::Registry;
use tracing::{info, warn};

use marketdata::alpaca::decode_trade_batch;
use marketdata::capture::{CaptureWriter, CapturedFrame};

use crate::backfill::{describe_backfill_metrics, update_last_ts, RestBackfiller};
use crate::backoff::Backoff;
use crate::config::{demanded_symbols, FeedConfig};
use crate::liveness::{self, Liveness, Probed};

/// The `source` tag stamped on every captured frame from this feed, and the
/// registry venue key equity symbols resolve against.
const CAPTURE_SOURCE: &str = "alpaca";

/// How long the connect→auth→subscribe handshake may take before we give up and
/// back off, rather than hang on an un-timed read (LESSONS §2).
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

const M_TRADES: &str = "feed_trades_produced_total";
const M_CORRECTIONS: &str = "feed_trade_corrections_produced_total";
const M_UNKNOWN: &str = "feed_unknown_symbol_total";
const M_NORMALIZE_ERR: &str = "feed_normalize_errors_total";
const M_PRODUCE_ERR: &str = "feed_produce_errors_total";
const M_RECONNECTS: &str = "feed_reconnects_total";
const M_FRAMES_CAPTURED: &str = "feed_frames_captured_total";
const M_ERROR_FRAMES: &str = "feed_stream_error_frames_total";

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
    /// `Trade` this session decodes — `EquityFeed::source` for the equity feed,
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
    liveness::describe_metrics();
    let liveness = Liveness::from_env();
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
            liveness,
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
            config.feed,
        )
    });
    let params = StreamParams {
        ws_url: config.ws_url,
        api_key: config.api_key,
        api_secret: config.api_secret,
        brokers: config.brokers,
        capture_path: config.capture_path,
        capture_source: CAPTURE_SOURCE.to_string(),
        source: config.feed.source() as i32,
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
    liveness: Liveness,
) -> anyhow::Result<()> {
    // Connect + authenticate + subscribe under the handshake timeout, so a
    // silent upstream fails fast rather than hanging a task that looks alive.
    // The SDK's auto-reconnect stays OFF: this loop owns reconnection, because
    // it is what resets the backoff only after a CLEAN connect and what counts
    // reconnects.
    let mut stream = tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
        let creds = alpaca_rs_client::rest::Credentials::Key {
            key_id: params.api_key.clone(),
            secret_key: params.api_secret.clone(),
        };
        let mut s =
            alpaca_rs_client::stream::data::MarketDataStream::connect(&params.ws_url, &creds)
                .await
                .context("websocket connect/authenticate")?;
        // Trades only — this task exists to produce `md.trades.v1`. Asking for
        // channels we do not consume would cost bandwidth and invite the
        // gap-detection counters to see streams nothing reads.
        s.subscribe(&alpaca_rs_client::stream::data::Subscription {
            trades: params.symbols.clone(),
            ..Default::default()
        })
        .await
        .context("subscribe")?;
        Ok::<_, anyhow::Error>(s)
    })
    .await
    .context("handshake timed out")??;

    // Authenticated and subscribed — this is the "clean connect" that resets the
    // backoff, so the next drop starts again from 1s.
    backoff.reset();
    info!(
        symbol_count = params.symbols.len(),
        "feed authenticated and subscribed"
    );

    let mut socket = AlpacaDataSocket {
        stream: &mut stream,
        symbols: &params.symbols,
        liveness,
    };
    stream_frames(
        &mut socket,
        registry,
        producer,
        capture,
        &params.capture_source,
        params.source,
        last_ts,
    )
    .await
}

/// The SDK stream plus what a liveness probe needs. Alpaca answers a subscribe
/// with its full `subscription` list, and re-subscribing the set already held
/// changes nothing, so a repeat subscribe is the probe (#108).
struct AlpacaDataSocket<'a> {
    stream: &'a mut alpaca_rs_client::stream::data::MarketDataStream,
    symbols: &'a [String],
    liveness: Liveness,
}

impl Probed for AlpacaDataSocket<'_> {
    type Frame = String;

    async fn next_frame(&mut self) -> anyhow::Result<Option<String>> {
        // `next_with_raw`, and the raw half is not merely for the capture: the
        // SDK's stream models carry prices and sizes as **f64**, and money is
        // never a float on this platform (principle 4). `handle_batch` parses
        // the raw wire text straight to `Decimal`, so a price never passes
        // through the SDK's typed view. The parsed batch is ignored.
        //
        // Cancel-safe, which `liveness::next_frame` relies on when its timer
        // wins. With auto-reconnect off (it is), `next_with_raw` awaits only
        // `ws.next()` (alpaca-rs-client 0.4.1 `stream/data.rs:696-727`); the
        // parse after it is synchronous. Partially read bytes live in the
        // socket's own state — tungstenite 0.30 `FrameCodec::in_buffer` and
        // `WebSocketContext::incomplete` — not in the dropped future, so the
        // next call resumes the same frame.
        let frame = self.stream.next_with_raw().await.context("read frame")?;
        Ok(frame.map(|(_batch, raw)| raw))
    }

    async fn probe(&mut self) -> anyhow::Result<()> {
        self.stream
            .subscribe(&alpaca_rs_client::stream::data::Subscription {
                trades: self.symbols.to_vec(),
                ..Default::default()
            })
            .await
            .context("liveness re-subscribe")
    }
}

/// The steady-state read loop: capture (if enabled), decode each text frame,
/// produce trades, answer pings, and return when the server closes so the
/// caller reconnects.
async fn stream_frames(
    socket: &mut AlpacaDataSocket<'_>,
    registry: &Registry,
    producer: &Producer,
    capture: &mut Option<CaptureWriter>,
    capture_source: &str,
    source: i32,
    last_ts: &mut HashMap<String, i64>,
) -> anyhow::Result<()> {
    // A silent socket is probed, and one that stays silent ends the session
    // with an error, so the caller reconnects instead of waiting forever.
    let liveness = socket.liveness;
    while let Some(raw) = liveness::next_frame(socket, liveness, "alpaca_data").await? {
        if let Some(writer) = capture {
            // One frame is a BATCH of messages; capture it once, verbatim.
            let frame = CapturedFrame {
                source: capture_source.to_string(),
                ts_recv_ns: now_unix_ns(),
                payload: raw.clone(),
            };
            match writer.write_frame(&frame) {
                Ok(()) => metrics::counter!(M_FRAMES_CAPTURED).increment(1),
                Err(err) => warn!(error = %err, "capture write failed"),
            }
        }
        handle_batch(&raw, registry, producer, source, last_ts).await
    }
    warn!("server closed the stream");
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
    // Corrections go out BEFORE this batch's trades are produced, though
    // nothing depends on it: a correction names a print the vendor already
    // sent, and the consolidator applies it whichever of the two lands first.
    for correction in decoded.corrections {
        info!(
            instrument_id = %correction.instrument_id,
            kind = correction.kind,
            orig_seq = correction.orig_seq,
            "trade correction received"
        );
        match producer.send(&correction).await {
            Ok(()) => metrics::counter!(M_CORRECTIONS).increment(1),
            Err(err) => {
                warn!(error = %err, "produce trade correction failed");
                metrics::counter!(M_PRODUCE_ERR).increment(1);
            }
        }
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

fn describe_metrics() {
    metrics::describe_counter!(M_TRADES, "normalized trades produced to md.trades.v1");
    metrics::describe_counter!(
        M_CORRECTIONS,
        "trade corrections/cancels produced to md.trade_corrections.v1"
    );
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
