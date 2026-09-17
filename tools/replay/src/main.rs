//! Plays a captured NDJSON vendor frame log back onto the local bus at 1x-Nx
//! (or as fast as possible). This is the laptop/CI data source: it decodes
//! captured frames through the SAME normalizer the live feed handler uses
//! (`marketdata::alpaca::decode_trade_batch`), so replay reproduces identical
//! trades — and therefore identical candles — from identical wire bytes, with
//! one deliberate difference: they carry `Source::Replay`, not the live feed's
//! source, so a played-back tape is never mistaken for a live one. A backtest
//! gate pinned by `PROMOTION_BACKTEST_BAR_SOURCE` to a live source therefore
//! reads none of it.

mod pace;

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::time::Duration;

use bus::Producer;
use contracts::proto::market::Source;
use contracts::registry::Registry;
use marketdata::alpaca::decode_trade_batch;
use marketdata::broker_orders::decode_order_update;
use marketdata::capture::CapturedFrame;

/// Env-driven replay configuration. `REPLAY_PATH` is required; everything
/// else has a dev-safe default (CLAUDE.md: no config constants in code).
struct Config {
    brokers: String,
    path: String,
    speed: f64,
    source_filter: Option<String>,
}

impl Config {
    fn from_env() -> anyhow::Result<Self> {
        let brokers = common::config::env_or("KAFKA_BROKERS", "localhost:9092");
        let path = std::env::var("REPLAY_PATH")
            .map_err(|_| anyhow::anyhow!("REPLAY_PATH must point at a capture NDJSON file"))?;
        let speed = parse_speed(&common::config::env_or("REPLAY_SPEED", "max"));
        let source_filter = std::env::var("REPLAY_SOURCE_FILTER").ok();
        Ok(Self {
            brokers,
            path,
            speed,
            source_filter,
        })
    }
}

/// Parse `REPLAY_SPEED`: `"max"` (any case) or `"0"` means as-fast-as-possible
/// (represented internally as `0.0`, matching `pace::delay_ns`'s max-mode
/// convention); anything else parses as an `f64` multiplier, falling back to
/// max mode on a bogus value rather than failing to boot.
fn parse_speed(raw: &str) -> f64 {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("max") {
        return 0.0;
    }
    trimmed.parse::<f64>().unwrap_or(0.0)
}

/// Tally of one replay run, logged as the final summary.
#[derive(Debug, Default)]
struct Summary {
    frames_read: u64,
    bad_lines: u64,
    frames_skipped_source: u64,
    trades_produced: u64,
    corrections_produced: u64,
    updates_produced: u64,
    unknown_symbol: u64,
    malformed: u64,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();

    let config = Config::from_env()?;
    let registry = Registry::load_default()?;
    let producer = Producer::connect(&config.brokers)?;

    tracing::info!(
        path = %config.path,
        brokers = %config.brokers,
        speed = config.speed,
        source_filter = ?config.source_filter,
        "replay starting"
    );

    let summary = replay_file(
        &config.path,
        config.speed,
        config.source_filter.as_deref(),
        &registry,
        &producer,
    )
    .await?;

    tracing::info!(
        frames_read = summary.frames_read,
        bad_lines = summary.bad_lines,
        frames_skipped_source = summary.frames_skipped_source,
        trades_produced = summary.trades_produced,
        corrections_produced = summary.corrections_produced,
        updates_produced = summary.updates_produced,
        unknown_symbol = summary.unknown_symbol,
        malformed = summary.malformed,
        "replay complete"
    );

    Ok(())
}

/// Iterate a capture NDJSON file, pacing and decoding each matching frame.
/// A line that fails to parse as a [`CapturedFrame`] is logged and counted,
/// never fatal — one bad line shouldn't abort an otherwise-good replay.
async fn replay_file(
    path: impl AsRef<Path>,
    speed: f64,
    source_filter: Option<&str>,
    registry: &Registry,
    producer: &Producer,
) -> anyhow::Result<Summary> {
    let file = File::open(path.as_ref())
        .map_err(|err| anyhow::anyhow!("opening capture {}: {err}", path.as_ref().display()))?;
    let reader = BufReader::new(file);
    let mut summary = Summary::default();
    let mut prev_ts_recv_ns: Option<i64> = None;

    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }

        let frame = match CapturedFrame::from_ndjson_line(&line) {
            Ok(frame) => frame,
            Err(err) => {
                tracing::warn!(error = %err, "skipping unparseable capture line");
                summary.bad_lines += 1;
                continue;
            }
        };
        summary.frames_read += 1;

        if let Some(filter) = source_filter {
            if frame.source != filter {
                continue;
            }
        }

        if let Some(prev) = prev_ts_recv_ns {
            let delay = pace::delay_ns(prev, frame.ts_recv_ns, speed);
            if delay > 0 {
                tokio::time::sleep(Duration::from_nanos(delay)).await;
            }
        }
        prev_ts_recv_ns = Some(frame.ts_recv_ns);

        process_frame(&frame, registry, producer, &mut summary).await;
    }

    Ok(summary)
}

/// Decode and produce one captured frame, dispatching on its `source` tag
/// through the SAME normalizers the live handlers use. Unknown sources are
/// logged and skipped, not fatal.
async fn process_frame(
    frame: &CapturedFrame,
    registry: &Registry,
    producer: &Producer,
    summary: &mut Summary,
) {
    match route(&frame.source) {
        Route::Trades => process_trade_frame(frame, registry, producer, summary).await,
        Route::OrderUpdates => process_order_frame(frame, registry, producer, summary).await,
        Route::Unknown => {
            tracing::warn!(source = %frame.source, "unknown venue source in capture; skipping frame");
            summary.frames_skipped_source += 1;
        }
    }
}

/// Which normalizer a capture tag selects.
#[derive(Debug, PartialEq)]
enum Route {
    Trades,
    OrderUpdates,
    Unknown,
}

/// Dispatch on the capture tag each feed writes (`feed-handlers`
/// `CAPTURE_SOURCE` constants). The equity and crypto trade feeds share one
/// wire shape and one decoder; `alpaca_crypto` used to fall through to
/// "unknown" and a crypto capture replayed to zero trades (#112).
fn route(tag: &str) -> Route {
    match tag {
        // Alpaca equities and crypto market-data batches → md.trades.v1.
        "alpaca" | "alpaca_crypto" => Route::Trades,
        // Alpaca trading /stream order updates → broker.order_updates.v1.
        "alpaca_orders" => Route::OrderUpdates,
        _ => Route::Unknown,
    }
}

/// Every trade replay produces is stamped `Source::Replay`, whatever feed
/// captured it. Stamping the original feed's source (it used to be
/// `ALPACA_SIP` for everything) put played-back frames into `md_trades` and
/// `md_bars_1m` indistinguishable from live tape (#112). Which feed a frame
/// came from is still in the capture file's `source` tag.
///
/// The golden tests are unaffected: they call `decode_trade_batch` with the
/// LIVE feed's source, because what they pin is the live decode path.
const REPLAY_SOURCE: Source = Source::Replay;

/// Decode one captured market-data batch exactly as the live feed does, but
/// with replay provenance.
fn decode_captured_trades(
    frame: &CapturedFrame,
    registry: &Registry,
) -> marketdata::alpaca::BatchDecode {
    decode_trade_batch(
        &frame.payload,
        registry,
        frame.ts_recv_ns,
        REPLAY_SOURCE as i32,
    )
}

/// Decode and produce the trades in one captured market-data batch frame.
async fn process_trade_frame(
    frame: &CapturedFrame,
    registry: &Registry,
    producer: &Producer,
    summary: &mut Summary,
) {
    let decoded = decode_captured_trades(frame, registry);
    summary.unknown_symbol += decoded.unknown;
    summary.malformed += decoded.malformed;
    for err in &decoded.errors {
        tracing::warn!(payload = %err, "vendor error frame in capture");
    }

    for correction in &decoded.corrections {
        match producer.send(correction).await {
            Ok(()) => summary.corrections_produced += 1,
            Err(err) => tracing::warn!(
                error = %err,
                instrument_id = %correction.instrument_id,
                "replay produce failed"
            ),
        }
    }
    for trade in &decoded.trades {
        match producer.send(trade).await {
            Ok(()) => summary.trades_produced += 1,
            Err(err) => tracing::warn!(
                error = %err,
                instrument_id = %trade.instrument_id,
                "replay produce failed"
            ),
        }
    }
}

/// Decode and produce one captured broker order-update frame. Control frames
/// (`authorization`/`listening`) decode to `Ok(None)` and are skipped; an
/// unknown-symbol update is still produced (counted). Reproduces the captured
/// `ts_recv_ns` exactly, matching the trade path.
async fn process_order_frame(
    frame: &CapturedFrame,
    registry: &Registry,
    producer: &Producer,
    summary: &mut Summary,
) {
    let update = match decode_order_update(&frame.payload, registry, frame.ts_recv_ns) {
        Ok(Some(update)) => update,
        Ok(None) => return,
        Err(err) => {
            tracing::warn!(error = %err, "broker frame decode error in capture");
            summary.malformed += 1;
            return;
        }
    };
    if update.instrument_id.is_empty() && !update.venue_symbol.is_empty() {
        summary.unknown_symbol += 1;
    }
    match producer.send(&update).await {
        Ok(()) => summary.updates_produced += 1,
        Err(err) => tracing::warn!(
            error = %err,
            broker_order_id = %update.broker_order_id,
            "replay produce failed"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Same real-shaped Alpaca v2 trade frame used in marketdata::alpaca's own
    // tests: a known registry symbol (AAPL), JSON-number price/size.
    const AAPL_TRADE: &str = r#"{"T":"t","S":"AAPL","i":52983525029461,"x":"V","p":140.5,"s":10,"t":"2024-01-02T09:30:00.123456789Z","c":["@","I"],"z":"C"}"#;

    #[test]
    fn every_trade_feed_tag_routes_to_the_trade_decoder() {
        assert_eq!(route("alpaca"), Route::Trades);
        assert_eq!(route("alpaca_crypto"), Route::Trades);
        assert_eq!(route("alpaca_orders"), Route::OrderUpdates);
        assert_eq!(route("kraken"), Route::Unknown);
    }

    /// The committed REAL crypto capture replays to trades, and every one is
    /// labelled as a replay rather than as live tape.
    #[test]
    fn a_crypto_capture_replays_to_trades_stamped_as_replay() {
        let registry = Registry::load_default().unwrap();
        let raw = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/alpaca_crypto_trades.ndjson"
        ))
        .unwrap();
        let mut trades = Vec::new();
        for line in raw.lines().filter(|l| !l.trim().is_empty()) {
            let frame = CapturedFrame::from_ndjson_line(line).unwrap();
            assert_eq!(route(&frame.source), Route::Trades);
            trades.extend(decode_captured_trades(&frame, &registry).trades);
        }
        assert!(!trades.is_empty());
        assert!(trades.iter().all(|t| t.source == Source::Replay as i32));
    }

    #[test]
    fn parse_speed_recognizes_max_zero_and_numeric() {
        assert_eq!(parse_speed("max"), 0.0);
        assert_eq!(parse_speed("MAX"), 0.0);
        assert_eq!(parse_speed("0"), 0.0);
        assert_eq!(parse_speed("2"), 2.0);
        assert_eq!(parse_speed("bogus"), 0.0);
    }

    /// Proves replay reproduces the captured clock: an in-memory 2-line
    /// capture (one real-shaped alpaca trade batch, one control frame) is
    /// parsed via `CapturedFrame::from_ndjson_line` and decoded via the SAME
    /// `decode_trade_batch` the live feed handler uses. No broker involved.
    #[test]
    fn decodes_captured_frames_reproducing_the_captured_clock() {
        let registry = Registry::load_default().unwrap();

        let trade_frame = CapturedFrame {
            source: "alpaca".to_string(),
            ts_recv_ns: 1_704_187_800_500_000_000,
            payload: format!("[{AAPL_TRADE}]"),
        };
        let control_frame = CapturedFrame {
            source: "alpaca".to_string(),
            ts_recv_ns: 1_704_187_800_600_000_000,
            payload: r#"[{"T":"success","msg":"connected"}]"#.to_string(),
        };
        let ndjson = format!(
            "{}\n{}\n",
            trade_frame.to_ndjson_line(),
            control_frame.to_ndjson_line()
        );

        let mut trades_seen = 0usize;
        for line in ndjson.lines() {
            let frame = CapturedFrame::from_ndjson_line(line).unwrap();
            let decoded = decode_captured_trades(&frame, &registry);
            for trade in &decoded.trades {
                assert_eq!(trade.ts_recv_ns, frame.ts_recv_ns);
                assert_eq!(trade.source, Source::Replay as i32);
                assert_eq!(trade.instrument_id, "AAPL.US");
            }
            trades_seen += decoded.trades.len();
        }
        assert_eq!(trades_seen, 1);
    }
}
