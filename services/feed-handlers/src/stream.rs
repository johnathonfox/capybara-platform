//! The Alpaca equities stream task: connect → authenticate → subscribe → stream
//! normalized trades onto `md.trades.v1`, reconnecting with bounded backoff and
//! re-subscribing the full demanded set on every reconnect.
//!
//! Hardening carried from the legacy harvest (LESSONS §2): the auth→subscribe
//! handshake is JSON text wrapped in a timeout so a silent upstream fails fast
//! instead of hanging; the socket is dropped before each retry (a fresh connect,
//! never a half-open reuse); backoff resets only after a clean connect; and the
//! full symbol set is re-subscribed after every reconnect.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use common::time::now_unix_ns;
use contracts::registry::Registry;
use tokio::sync::watch;
use tracing::{info, warn};

use marketdata::alpaca::{decode_trade_batch_with, Resolver};
use marketdata::capture::{CaptureWriter, CapturedFrame};

use crate::backfill::{describe_backfill_metrics, GapTracker, RestBackfiller};
use crate::backoff::Backoff;
use crate::config::{demanded_symbols, FeedConfig};
use crate::followed::{self, FollowedConfig, FollowedSymbols};
use crate::liveness::{self, Liveness, Probed};
use crate::publish::{Kind, Publisher, M_CORRECTIONS, M_PRODUCE_ERR, M_TRADES};

/// The `source` tag stamped on every captured frame from this feed, and the
/// registry venue key equity symbols resolve against.
const CAPTURE_SOURCE: &str = "alpaca";

/// How long the connect→auth→subscribe handshake may take before we give up and
/// back off, rather than hang on an un-timed read (LESSONS §2).
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// How far past "subscribed" the backfill window reaches. A technical bound on
/// the vendor applying a subscription, not a business knob; over-reach costs
/// only a de-duplicated overlap.
const BACKFILL_END_MARGIN_NS: i64 = 2_000_000_000;

const M_UNKNOWN: &str = "feed_unknown_symbol_total";
const M_NORMALIZE_ERR: &str = "feed_normalize_errors_total";
const M_RECONNECTS: &str = "feed_reconnects_total";
const M_FRAMES_CAPTURED: &str = "feed_frames_captured_total";
const M_ERROR_FRAMES: &str = "feed_stream_error_frames_total";
const M_BACKFILL_OVERLAP: &str = "feed_backfill_overlap_dropped_total";
const M_CONNECTION_LIMIT: &str = "feed_connection_limit_refused_total";
const M_BACKFILL_SKIPPED: &str = "feed_backfill_followed_skipped_total";
const M_FOLLOWED_CHANGES: &str = "feed_followed_subscription_changes_total";
const M_PRINTS_COUNTED: &str = "feed_prints_counted_total";

/// Whether a session's error chain is Alpaca's 406 "connection limit
/// exceeded" (`F-15`). The SDK keeps the message and drops the numeric code
/// (`alpaca-rs-client` `expect_control`), so the message is what is matched.
pub(crate) fn is_connection_limit(chain: &str) -> bool {
    chain
        .to_ascii_lowercase()
        .contains("connection limit exceeded")
}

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
    /// Marked on the first frame read after subscribing, which is what lets
    /// the pod read ready (BACKLOG `F-36`, `ready`). `None` in tests and for
    /// a stream nothing waits on.
    pub subscribed: Option<crate::ready::Subscribed>,
    /// The followed equities this stream also carries (DECISIONS 23): the
    /// equities stream only. `None` carries the registry's symbols alone.
    pub followed: Option<FollowedFeed>,
    /// The index's stocks whose prints are counted and never published
    /// (W8, `prints`): the equities stream only, `None` elsewhere.
    pub prints: Option<Arc<crate::prints::PrintBook>>,
}

/// Told the followed symbols a stream's socket subscribes, whenever that
/// changes (`GET /feeds`).
pub type ReportFollowed = Arc<dyn Fn(&BTreeSet<String>) + Send + Sync>;

/// The followed equities for a stream (DECISIONS 23, `followed`): the set to
/// hold, and who is told what the socket now subscribes (`GET /feeds`).
pub struct FollowedFeed {
    pub rx: watch::Receiver<FollowedSymbols>,
    pub report: ReportFollowed,
    /// How long a reconnect's backfill may spend on followed symbols.
    pub backfill_budget: Duration,
}

/// Run one Alpaca stream forever: reconnect-with-backoff around a single
/// connected session, re-subscribing the full demanded set each time. An
/// optional `backfiller` fills the disconnect window once a reconnect is up
/// (equities only today; the crypto feed passes `None`).
pub async fn run_stream(
    mut params: StreamParams,
    registry: Arc<Registry>,
    mut backfiller: Option<RestBackfiller>,
) -> anyhow::Result<()> {
    describe_metrics();
    describe_backfill_metrics();
    liveness::describe_metrics();
    // Queues without waiting for the broker (BACKLOG `F-36`): a read loop that
    // waited on each acknowledgement fell behind SIP and was dropped as a slow
    // client.
    let publisher = Publisher::connect(&params.brokers).context("connect kafka producer")?;
    info!(symbol_count = params.symbols.len(), url = %params.ws_url, "feed handler starting");

    let mut capture = match &params.capture_path {
        Some(path) => {
            info!(path = %path, "raw-payload capture enabled");
            Some(CaptureWriter::open(path).context("open capture file")?)
        }
        None => None,
    };

    // What the feed has seen per instrument. Drives the disconnect-window
    // backfill: on the default path (backfill disabled) it is populated but
    // never read, and never drops a live trade (nothing is ever backfilled).
    let mut gaps = GapTracker::default();

    let mut followed = params.followed.take();
    let mut backoff = Backoff::new();
    loop {
        match session(
            &params,
            &registry,
            &publisher,
            &mut backoff,
            &mut capture,
            &mut gaps,
            backfiller.as_mut(),
            followed.as_mut(),
        )
        .await
        {
            // A clean end (server closed) still means we must reconnect.
            Ok(()) => warn!(url = %params.ws_url, "feed session ended; reconnecting"),
            // `{:#}` prints the whole chain, so a refusal names Alpaca's own
            // message ("insufficient subscription", "connection limit
            // exceeded"), not just "websocket connect/authenticate".
            Err(err) => {
                let chain = format!("{err:#}");
                if is_connection_limit(&chain) {
                    // `F-15`: Alpaca refuses the NEWCOMER and leaves the
                    // incumbent connected, so the only symptom would otherwise
                    // be a feed that is silently empty. Say so loudly.
                    metrics::counter!(M_CONNECTION_LIMIT).increment(1);
                    tracing::error!(
                        url = %params.ws_url,
                        error = %chain,
                        "Alpaca refused the market-data socket: the account's connection limit is \
                         reached, so another environment holds it. Only one environment per \
                         account may set DATA_SOURCE=live or live_paper (BACKLOG F-15)"
                    );
                } else {
                    warn!(url = %params.ws_url, error = %chain, "feed session failed; reconnecting")
                }
            }
        }
        metrics::counter!(M_RECONNECTS).increment(1);
        tokio::time::sleep(backoff.next_delay()).await;
    }
}

/// The equities entry point (unchanged behavior): build `StreamParams` from the
/// equity `FeedConfig`, wire the REST backfiller when enabled, and run.
pub async fn run(
    config: FeedConfig,
    registry: Arc<Registry>,
    subscribed: Option<crate::ready::Subscribed>,
    followed: Option<FollowedFeed>,
    prints: Option<Arc<crate::prints::PrintBook>>,
) -> anyhow::Result<()> {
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
        subscribed,
        followed,
        prints,
    };
    run_stream(params, registry, backfiller).await
}

/// The followed-equity feed for the equities stream: start polling the set
/// and hand the stream its receiver.
pub fn followed_feed(
    registry: Arc<Registry>,
    cfg: FollowedConfig,
    report: ReportFollowed,
) -> FollowedFeed {
    FollowedFeed {
        rx: followed::spawn(registry, cfg),
        report,
        backfill_budget: cfg.backfill_budget,
    }
}

/// Once a reconnect is subscribed, and before its first live frame is read,
/// fetch `[newest print seen, end_ns]` per demanded symbol and produce
/// the prints the feed missed onto `md.trades.v1` (#110: the window used to be
/// fetched when the old session ENDED, so the backoff sleep and the handshake
/// were never covered). A symbol with nothing seen yet is skipped — there is
/// no window to measure. One symbol's failure is logged and does not block the
/// others.
///
/// The registry's symbols go first and unbounded, exactly as before followed
/// equities existed. The followed ones (DECISIONS 23) follow within
/// `followed_budget`: the live socket is not read while this runs, and Alpaca
/// drops a slow client whose server-side buffer fills (`407`, BACKLOG
/// `F-36`), so up to 20 more symbols must not hold it unread without bound. A
/// followed symbol the budget does not reach keeps its window in `gaps`, so
/// the next reconnect still covers it, and the nightly `--repair-live` run
/// rebuilds any minute it left short.
#[allow(clippy::too_many_arguments)]
async fn backfill_gaps(
    backfiller: &mut RestBackfiller,
    registry_symbols: &[String],
    followed: &BTreeSet<String>,
    followed_budget: Duration,
    registry: &Registry,
    publisher: &Publisher,
    gaps: &mut GapTracker,
    end_ns: i64,
) {
    gaps.begin_backfill();
    let resolver = Resolver::with_followed(registry, followed);
    let started = tokio::time::Instant::now();
    let followed_deadline = started + followed_budget;
    let order = registry_symbols
        .iter()
        .map(|s| (s, None))
        .chain(followed.iter().map(|s| (s, Some(followed_deadline))));
    for (symbol, deadline) in order {
        let Some(instrument_id) = resolver.resolve(symbol) else {
            continue;
        };
        let Some(start_ns) = gaps.window_start(&instrument_id) else {
            continue;
        };
        if deadline.is_some_and(|d| tokio::time::Instant::now() >= d) {
            metrics::counter!(M_BACKFILL_SKIPPED).increment(1);
            warn!(symbol = %symbol, budget_ms = followed_budget.as_millis() as u64, "REST backfill skipped: the followed symbols' budget is spent; the next reconnect still covers this window");
            continue;
        }
        match backfiller
            .backfill_symbol(
                symbol, start_ns, end_ns, resolver, deadline, publisher, gaps,
            )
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
#[allow(clippy::too_many_arguments)]
async fn session(
    params: &StreamParams,
    registry: &Registry,
    publisher: &Publisher,
    backoff: &mut Backoff,
    capture: &mut Option<CaptureWriter>,
    gaps: &mut GapTracker,
    backfiller: Option<&mut RestBackfiller>,
    mut followed: Option<&mut FollowedFeed>,
) -> anyhow::Result<()> {
    // The followed set as it stands now: this connect subscribes it whole,
    // and any later change arrives as a diff (`stream_frames`).
    let mut held: BTreeSet<String> = match followed.as_mut() {
        Some(f) => (**f.rx.borrow_and_update()).clone(),
        None => BTreeSet::new(),
    };
    // The registry's symbols and the counted ones (W8) are always held; the
    // followed ones come and go. Backfill stays the registry's and the
    // followed ones': the counted stocks are never published.
    let base_symbols = with_prints(&params.symbols, params.prints.as_deref());
    let symbols = followed::session_symbols(&base_symbols, &held);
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
            trades: symbols.clone(),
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
    // `url` tells the equity and crypto streams apart in the log; the
    // deploy's stream check reads only its own (check-trade-stream.sh).
    info!(
        symbol_count = symbols.len(),
        followed = held.len(),
        url = %params.ws_url,
        "feed authenticated and subscribed"
    );
    if let Some(f) = followed.as_deref() {
        (f.report)(&held);
    }

    // Subscribed, so the new session's trades are already queueing on the
    // socket: fill the gap up to here BEFORE reading them, so the bus sees the
    // missed prints ahead of the live ones. The window end overshoots
    // "subscribed" by a margin, because the vendor applies the subscription a
    // little after we send it; whatever that overlap fetches twice is dropped
    // from the live side by `gaps`.
    if let Some(backfiller) = backfiller {
        let end_ns = now_unix_ns().saturating_add(BACKFILL_END_MARGIN_NS);
        let budget = followed
            .as_deref()
            .map_or(Duration::ZERO, |f| f.backfill_budget);
        backfill_gaps(
            backfiller,
            &params.symbols,
            &held,
            budget,
            registry,
            publisher,
            gaps,
            end_ns,
        )
        .await;
    }

    let mut socket = AlpacaDataSocket {
        stream: &mut stream,
        symbols,
        liveness: Liveness::from_env(),
    };
    stream_frames(
        &mut socket,
        registry,
        publisher,
        capture,
        &params.capture_source,
        params.source,
        gaps,
        params.subscribed.as_ref(),
        Followed {
            feed: followed,
            held: &mut held,
            registry_symbols: &base_symbols,
        },
        params.prints.as_deref(),
    )
    .await
}

/// `registry` and then each counted symbol not already in it.
fn with_prints(registry: &[String], prints: Option<&crate::prints::PrintBook>) -> Vec<String> {
    let mut all = registry.to_vec();
    if let Some(book) = prints {
        all.extend(
            book.symbols()
                .iter()
                .filter(|s| !registry.contains(s))
                .cloned(),
        );
    }
    all
}

/// A session's followed equities: the feed it listens to, what the socket
/// holds now, and the registry's symbols that are always held.
struct Followed<'a> {
    feed: Option<&'a mut FollowedFeed>,
    held: &'a mut BTreeSet<String>,
    /// The registry's symbols and the counted ones (W8): always held.
    registry_symbols: &'a [String],
}

impl Followed<'_> {
    /// Apply a change to the set, if one is waiting, as `unsubscribe` and
    /// `subscribe` messages on the live socket, without reconnecting. A
    /// failed send ends the session, and the reconnect subscribes the whole
    /// current set. The poller ending (`Err`) is no change.
    async fn apply(&mut self, socket: &mut AlpacaDataSocket<'_>) -> anyhow::Result<()> {
        let Some(feed) = self.feed.as_deref_mut() else {
            return Ok(());
        };
        if !feed.rx.has_changed().unwrap_or(false) {
            return Ok(());
        }
        let wanted = (**feed.rx.borrow_and_update()).clone();
        let change = followed::diff(self.held, &wanted);
        if change.is_empty() {
            return Ok(());
        }
        if !change.unsubscribe.is_empty() {
            socket
                .stream
                .unsubscribe(&alpaca_rs_client::stream::data::Subscription {
                    trades: change.unsubscribe.clone(),
                    ..Default::default()
                })
                .await
                .context("unsubscribe unfollowed equities")?;
        }
        if !change.subscribe.is_empty() {
            socket
                .stream
                .subscribe(&alpaca_rs_client::stream::data::Subscription {
                    trades: change.subscribe.clone(),
                    ..Default::default()
                })
                .await
                .context("subscribe followed equities")?;
        }
        *self.held = wanted;
        // The liveness probe re-subscribes the whole set: it must be the set
        // the socket now holds, or a probe would bring back an unfollowed one.
        socket.symbols = followed::session_symbols(self.registry_symbols, self.held);
        metrics::counter!(M_FOLLOWED_CHANGES).increment(1);
        info!(
            subscribed = ?change.subscribe,
            unsubscribed = ?change.unsubscribe,
            followed = self.held.len(),
            "followed equities: subscription changed"
        );
        (feed.report)(self.held);
        Ok(())
    }
}

/// The SDK stream plus what a liveness probe needs. Alpaca answers a subscribe
/// with its full `subscription` list, and re-subscribing the set already held
/// changes nothing, so a repeat subscribe is the probe (#108).
struct AlpacaDataSocket<'a> {
    stream: &'a mut alpaca_rs_client::stream::data::MarketDataStream,
    /// Everything the socket subscribes now: the registry's equities and the
    /// followed ones.
    symbols: Vec<String>,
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
                trades: self.symbols.clone(),
                ..Default::default()
            })
            .await
            .context("liveness re-subscribe")
    }
}

/// The steady-state read loop: capture (if enabled), decode each text frame,
/// produce trades, answer pings, and return when the server closes so the
/// caller reconnects.
#[allow(clippy::too_many_arguments)]
async fn stream_frames(
    socket: &mut AlpacaDataSocket<'_>,
    registry: &Registry,
    publisher: &Publisher,
    capture: &mut Option<CaptureWriter>,
    capture_source: &str,
    source: i32,
    gaps: &mut GapTracker,
    subscribed: Option<&crate::ready::Subscribed>,
    mut followed: Followed<'_>,
    prints: Option<&crate::prints::PrintBook>,
) -> anyhow::Result<()> {
    // A silent socket is probed, and one that stays silent ends the session
    // with an error, so the caller reconnects instead of waiting forever.
    let liveness = socket.liveness;
    while let Some(raw) = liveness::next_frame(socket, liveness, "alpaca_data").await? {
        // The first frame after the subscribe is Alpaca's answer to it (or a
        // print, which comes later still): the socket is live, so a deploy
        // may now stop the old pod (`ready`, BACKLOG `F-36`).
        if let Some(subscribed) = subscribed {
            subscribed.mark();
        }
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
        // The counted stocks resolve like followed ones so the shared decoder
        // reads them; `handle_batch` counts them and publishes only what the
        // registry or the followed set owns.
        let resolve: std::borrow::Cow<'_, BTreeSet<String>> = match prints {
            Some(book) => {
                std::borrow::Cow::Owned(followed.held.union(book.symbols()).cloned().collect())
            }
            None => std::borrow::Cow::Borrowed(&*followed.held),
        };
        let resolver = Resolver::with_followed(registry, &resolve);
        let count = prints.map(|book| Counted {
            book,
            registry,
            held: &*followed.held,
        });
        handle_batch(&raw, resolver, publisher, source, gaps, count).await;
        // A quiet socket still comes round here: liveness probes it every
        // `FEED_IDLE_PROBE_SECS` of silence and its answer is a frame.
        followed.apply(socket).await?;
    }
    warn!("server closed the stream");
    Ok(())
}

/// Decode a batch through the shared normalizer, queue each trade on the bus,
/// and fold the decode counts into the existing unknown/malformed metrics.
/// Every decoded trade goes through `gaps`, which moves the disconnect-window
/// edge and drops a print the reconnect backfill already produced. Nothing
/// here waits for the broker (`publish.rs`), so the socket is read as fast as
/// frames decode.
/// The prints count (W8) for one batch: the book, and what decides that a
/// counted stock's trade is also published (the registry or the followed set
/// owns it).
struct Counted<'a> {
    book: &'a crate::prints::PrintBook,
    registry: &'a Registry,
    held: &'a BTreeSet<String>,
}

impl Counted<'_> {
    /// Count `trade` if its stock is counted; `true` when it must not be
    /// published (counted only).
    fn take(&self, trade: &contracts::proto::market::Trade) -> bool {
        let Some(sym) = self.book.watched(trade) else {
            return false;
        };
        self.book.observe(&sym, trade);
        metrics::counter!(M_PRINTS_COUNTED).increment(1);
        !self.held.contains(&sym) && self.registry.resolve(CAPTURE_SOURCE, &sym).is_none()
    }
}

async fn handle_batch(
    text: &str,
    resolver: Resolver<'_>,
    publisher: &Publisher,
    source: i32,
    gaps: &mut GapTracker,
    counted: Option<Counted<'_>>,
) {
    let decoded = decode_trade_batch_with(text, resolver, now_unix_ns(), source);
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
        warn!(frame = %err, source, "alpaca stream error frame");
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
        publisher.publish(&correction, Kind::Correction).await;
    }
    for trade in decoded.trades {
        if counted.as_ref().is_some_and(|c| c.take(&trade)) {
            continue;
        }
        if !gaps.admit_live(
            &trade.instrument_id,
            trade.ts_event_ns,
            &trade.exchange,
            trade.seq,
        ) {
            metrics::counter!(M_BACKFILL_OVERLAP).increment(1);
            continue;
        }
        publisher.publish(&trade, Kind::Trade).await;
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
    metrics::describe_counter!(
        M_BACKFILL_OVERLAP,
        "live trades dropped because the reconnect backfill already produced them"
    );
    metrics::describe_counter!(
        M_CONNECTION_LIMIT,
        "market-data sessions Alpaca refused at its connection limit (BACKLOG F-15)"
    );
    metrics::describe_counter!(
        M_BACKFILL_SKIPPED,
        "followed symbols a reconnect's backfill left for the next one, its budget spent"
    );
    metrics::describe_counter!(
        M_PRINTS_COUNTED,
        "trades in the index's stocks counted for the watch's prints (W8), never published"
    );
    metrics::describe_counter!(
        M_FOLLOWED_CHANGES,
        "followed-equity subscription changes applied to the live socket"
    );
}

#[cfg(test)]
mod f15_tests {
    use super::is_connection_limit;

    /// `F-15`: Alpaca's 406 as the SDK words it, in an anyhow chain.
    #[test]
    fn a_connection_limit_refusal_is_recognised() {
        assert!(is_connection_limit(
            "websocket connect/authenticate: stream error: connection limit exceeded"
        ));
        assert!(is_connection_limit("Connection Limit Exceeded"));
        assert!(!is_connection_limit(
            "websocket connect/authenticate: insufficient subscription"
        ));
    }
}

#[cfg(test)]
mod ready_tests {
    use std::sync::Arc;
    use std::time::Duration;

    use contracts::registry::Registry;
    use futures_util::{SinkExt, StreamExt};
    use tokio::sync::oneshot;
    use tokio_tungstenite::tungstenite::Message;

    use super::{run_stream, StreamParams};
    use crate::ready;

    /// BACKLOG `F-36`: against a stand-in Alpaca socket, the stream is not
    /// ready when its subscribe has been sent, only when Alpaca's answer to
    /// it has been read. A deploy that stopped the old pod at the send lost
    /// the prints of the moment until the answer.
    #[tokio::test]
    async fn a_stream_is_ready_on_alpacas_answer_to_its_subscribe_not_before() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (sent_tx, sent_rx) = oneshot::channel::<String>();
        let (answer_tx, answer_rx) = oneshot::channel::<()>();
        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            let say = |s: &str| Message::Text(s.to_string());
            ws.send(say(r#"[{"T":"success","msg":"connected"}]"#))
                .await
                .unwrap();
            let _auth = ws.next().await;
            ws.send(say(r#"[{"T":"success","msg":"authenticated"}]"#))
                .await
                .unwrap();
            let subscribe = ws.next().await.unwrap().unwrap();
            sent_tx.send(subscribe.to_string()).unwrap();
            answer_rx.await.unwrap();
            ws.send(say(
                r#"[{"T":"subscription","trades":["AAPL"],"quotes":[],"bars":[]}]"#,
            ))
            .await
            .unwrap();
            while ws.next().await.is_some() {}
        });

        let (subscribed, pending) = ready::pair("alpaca_equities");
        let params = StreamParams {
            ws_url: format!("ws://{addr}"),
            api_key: "key".into(),
            api_secret: "secret".into(),
            // Never reached: no print is produced here.
            brokers: "127.0.0.1:1".into(),
            capture_path: None,
            capture_source: "alpaca".into(),
            source: 1,
            symbols: vec!["AAPL".into()],
            subscribed: Some(subscribed),
            followed: None,
            prints: None,
        };
        let registry = Arc::new(Registry::load_default().unwrap());
        let stream = tokio::spawn(run_stream(params, registry, None));
        let wait = tokio::spawn(ready::wait_all(vec![pending], Duration::from_secs(30)));

        let subscribe = tokio::time::timeout(Duration::from_secs(10), sent_rx)
            .await
            .expect("the stream subscribes")
            .unwrap();
        assert!(subscribe.contains(r#""action":"subscribe""#), "{subscribe}");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            !wait.is_finished(),
            "a subscribe sent but unanswered is not ready"
        );

        answer_tx.send(()).unwrap();
        let outcome = tokio::time::timeout(Duration::from_secs(10), wait)
            .await
            .expect("ready once the answer is read")
            .unwrap();
        assert_eq!(outcome.subscribed, ["alpaca_equities"]);
        stream.abort();
    }
}

#[cfg(test)]
mod followed_tests {
    use std::collections::BTreeSet;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use contracts::registry::Registry;
    use futures_util::{SinkExt, StreamExt};
    use tokio::sync::{mpsc, watch};
    use tokio_tungstenite::tungstenite::Message;

    use super::{run_stream, FollowedFeed, StreamParams};
    use crate::followed::FollowedSymbols;

    fn set(v: &[&str]) -> BTreeSet<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    async fn next(got: &mut mpsc::UnboundedReceiver<serde_json::Value>) -> serde_json::Value {
        tokio::time::timeout(Duration::from_secs(10), got.recv())
            .await
            .expect("a message from the stream")
            .unwrap()
    }

    /// A stand-in for Alpaca's REST trades endpoint: an empty page for any
    /// symbol, recording which symbols were asked for.
    async fn rest_stub() -> (String, Arc<Mutex<Vec<String>>>) {
        use axum::extract::{Path, State};
        let asked: Arc<Mutex<Vec<String>>> = Arc::default();
        let app =
            axum::Router::new()
                .route(
                    "/v2/stocks/{symbol}/trades",
                    axum::routing::get(
                        |State(asked): State<Arc<Mutex<Vec<String>>>>,
                         Path(symbol): Path<String>| async move {
                            asked.lock().unwrap().push(symbol.clone());
                            axum::Json(serde_json::json!({
                                "trades": [], "symbol": symbol, "next_page_token": null
                            }))
                        },
                    ),
                )
                .with_state(asked.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), asked)
    }

    /// A reconnect backfills the registry's symbols first and unbounded, as
    /// before; followed symbols only within their budget, so they cannot hold
    /// the live socket unread without bound. A spent budget skips them, it
    /// does not touch the registry's.
    #[tokio::test]
    async fn a_reconnect_backfills_followed_symbols_only_within_their_budget() {
        let registry = Registry::load_default().unwrap();
        let publisher = crate::publish::Publisher::connect("127.0.0.1:1").unwrap();
        let followed = set(&["NVDA", "TSLA"]);
        for (budget, want) in [
            (Duration::ZERO, vec!["AAPL"]),
            (Duration::from_secs(10), vec!["AAPL", "NVDA", "TSLA"]),
        ] {
            let (url, asked) = rest_stub().await;
            let mut backfiller = crate::backfill::RestBackfiller::new(
                url,
                "key".into(),
                "secret".into(),
                Duration::from_millis(1),
                crate::config::EquityFeed::Sip,
            );
            let mut gaps = crate::backfill::GapTracker::default();
            for (i, id) in ["AAPL.US", "NVDA.US", "TSLA.US"].iter().enumerate() {
                gaps.admit_live(id, 1_000_000_000, "V", i as u64 + 1);
            }
            super::backfill_gaps(
                &mut backfiller,
                &["AAPL".to_string()],
                &followed,
                budget,
                &registry,
                &publisher,
                &mut gaps,
                2_000_000_000,
            )
            .await;
            assert_eq!(*asked.lock().unwrap(), want, "budget {budget:?}");
        }
    }

    /// DECISIONS 23, #260: against a stand-in Alpaca socket, a connect
    /// subscribes the registry's equities and the followed set; a change to
    /// the set becomes an `unsubscribe` and a `subscribe` on the SAME socket,
    /// with no reconnect; and the stream reports what it now holds.
    #[tokio::test]
    async fn a_change_to_the_set_is_applied_on_the_live_socket_without_a_reconnect() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (got_tx, mut got) = mpsc::unbounded_channel::<serde_json::Value>();
        let (nudge_tx, mut nudge) = mpsc::unbounded_channel::<()>();
        let accepts = Arc::new(Mutex::new(0u32));
        let accepted = accepts.clone();
        tokio::spawn(async move {
            loop {
                let (tcp, _) = listener.accept().await.unwrap();
                *accepted.lock().unwrap() += 1;
                let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
                let say = |s: &str| Message::Text(s.to_string());
                ws.send(say(r#"[{"T":"success","msg":"connected"}]"#))
                    .await
                    .unwrap();
                let _auth = ws.next().await;
                ws.send(say(r#"[{"T":"success","msg":"authenticated"}]"#))
                    .await
                    .unwrap();
                loop {
                    tokio::select! {
                        msg = ws.next() => match msg {
                            Some(Ok(Message::Text(t))) => {
                                got_tx.send(serde_json::from_str(&t).unwrap()).unwrap();
                            }
                            Some(Ok(_)) => {}
                            _ => break,
                        },
                        Some(()) = nudge.recv() => {
                            // Any frame: the read loop comes round and applies
                            // a waiting change.
                            ws.send(say(r#"[{"T":"subscription","trades":[]}]"#)).await.unwrap();
                        }
                    }
                }
            }
        });

        let (tx, rx) = watch::channel::<FollowedSymbols>(Arc::new(set(&["TSLA"])));
        let reported: Arc<Mutex<Vec<BTreeSet<String>>>> = Arc::default();
        let sink = reported.clone();
        let params = StreamParams {
            ws_url: format!("ws://{addr}"),
            api_key: "key".into(),
            api_secret: "secret".into(),
            brokers: "127.0.0.1:1".into(),
            capture_path: None,
            capture_source: "alpaca".into(),
            source: 1,
            symbols: vec!["AAPL".into(), "SPY".into()],
            subscribed: None,
            followed: Some(FollowedFeed {
                rx,
                report: Arc::new(move |held: &BTreeSet<String>| {
                    sink.lock().unwrap().push(held.clone())
                }),
                backfill_budget: Duration::from_secs(10),
            }),
            prints: None,
        };
        let registry = Arc::new(Registry::load_default().unwrap());
        let stream = tokio::spawn(run_stream(params, registry, None));
        let first = next(&mut got).await;
        assert_eq!(first["action"], "subscribe");
        assert_eq!(
            first["trades"],
            serde_json::json!(["AAPL", "SPY", "TSLA"]),
            "the registry's equities, then the followed set"
        );

        // TSLA unfollowed, NVDA followed.
        tx.send(Arc::new(set(&["NVDA"]))).unwrap();
        nudge_tx.send(()).unwrap();
        let unsub = next(&mut got).await;
        assert_eq!(unsub["action"], "unsubscribe");
        assert_eq!(unsub["trades"], serde_json::json!(["TSLA"]));
        let sub = next(&mut got).await;
        assert_eq!(sub["action"], "subscribe");
        assert_eq!(sub["trades"], serde_json::json!(["NVDA"]));

        assert_eq!(*accepts.lock().unwrap(), 1, "no reconnect");
        assert_eq!(
            *reported.lock().unwrap(),
            vec![set(&["TSLA"]), set(&["NVDA"])],
            "/feeds hears what the socket holds, at connect and after the change"
        );
        stream.abort();
    }

    #[test]
    fn a_counted_stock_is_counted_and_only_a_registry_or_followed_one_published() {
        use contracts::proto::market::Trade;
        let registry = Registry::load_default().unwrap();
        let book = crate::prints::PrintBook::new(
            ["NVDA".to_string(), "SOXL".to_string(), "AMD".to_string()].into(),
            rust_decimal::Decimal::from(1_000_000),
        );
        let held: BTreeSet<String> = ["AMD".to_string()].into();
        let c = crate::stream::Counted {
            book: &book,
            registry: &registry,
            held: &held,
        };
        let t = |id: &str| Trade {
            instrument_id: id.into(),
            price: "10".into(),
            size: "1".into(),
            exchange: "D".into(),
            ts_event_ns: 1_796_310_000_000_000_000,
            ..Default::default()
        };
        assert!(c.take(&t("NVDA.US")), "counted only: never published");
        assert!(
            !c.take(&t("SOXL.US")),
            "the registry's: counted and published"
        );
        assert!(!c.take(&t("AMD.US")), "followed: counted and published");
        assert!(!c.take(&t("AAPL.US")), "not counted: published as before");
        let r = book.report(0);
        let syms: Vec<&str> = r.symbols.iter().map(|s| s.symbol.as_str()).collect();
        assert_eq!(syms, vec!["AMD", "NVDA", "SOXL"]);
    }

    #[test]
    fn the_counted_stocks_join_the_subscription_once() {
        let book = crate::prints::PrintBook::new(
            ["NVDA".to_string(), "SOXL".to_string()].into(),
            rust_decimal::Decimal::ONE,
        );
        let reg = vec!["AAPL".to_string(), "SOXL".to_string()];
        assert_eq!(
            crate::stream::with_prints(&reg, Some(&book)),
            vec!["AAPL", "SOXL", "NVDA"]
        );
        assert_eq!(crate::stream::with_prints(&reg, None), reg);
    }
}
