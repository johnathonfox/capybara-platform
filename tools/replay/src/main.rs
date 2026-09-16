//! Plays a captured NDJSON vendor frame log back onto the local bus at 1x-Nx
//! (or as fast as possible). This is the laptop/CI data source: it decodes
//! captured frames through the SAME normalizer the live feed handler uses
//! (`marketdata::alpaca::decode_trade_batch`), so replay reproduces identical
//! trades — and therefore identical candles — from identical wire bytes.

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
    match frame.source.as_str() {
        // Alpaca equities market-data batch → md.trades.v1.
        "alpaca" => process_trade_frame(frame, registry, producer, summary).await,
        // Alpaca trading /stream order updates → broker.order_updates.v1.
        "alpaca_orders" => process_order_frame(frame, registry, producer, summary).await,
        other => {
            tracing::warn!(source = %other, "unknown venue source in capture; skipping frame");
            summary.frames_skipped_source += 1;
        }
    }
}

/// Map a captured frame's `source` tag back to the proto `Source` it was
/// originally decoded with, so replay reproduces the ORIGINAL provenance
/// rather than always stamping the equity default. `"alpaca_crypto"` is the
/// crypto feed's capture-file tag (see `crypto_trades::CAPTURE_SOURCE`);
/// everything else — including the equity feed's `"alpaca"` tag — maps to
/// `Source::AlpacaSip`, which is what keeps the existing equity golden
/// fixture byte-identical.
fn source_for_capture_tag(tag: &str) -> i32 {
    match tag {
        "alpaca_crypto" => Source::AlpacaCrypto as i32,
        _ => Source::AlpacaSip as i32,
    }
}

/// Decode and produce the trades in one captured market-data batch frame.
async fn process_trade_frame(
    frame: &CapturedFrame,
    registry: &Registry,
    producer: &Producer,
    summary: &mut Summary,
) {
    let source = source_for_capture_tag(&frame.source);
    let decoded = decode_trade_batch(&frame.payload, registry, frame.ts_recv_ns, source);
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
    fn source_for_capture_tag_maps_crypto_tag_to_alpaca_crypto() {
        assert_eq!(
            source_for_capture_tag("alpaca_crypto"),
            Source::AlpacaCrypto as i32
        );
    }

    #[test]
    fn source_for_capture_tag_defaults_everything_else_to_alpaca_sip() {
        assert_eq!(source_for_capture_tag("alpaca"), Source::AlpacaSip as i32);
        assert_eq!(
            source_for_capture_tag("alpaca_orders"),
            Source::AlpacaSip as i32
        );
        assert_eq!(source_for_capture_tag("unknown"), Source::AlpacaSip as i32);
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
            let source = source_for_capture_tag(&frame.source);
            let decoded = decode_trade_batch(&frame.payload, &registry, frame.ts_recv_ns, source);
            for trade in &decoded.trades {
                assert_eq!(trade.ts_recv_ns, frame.ts_recv_ns);
                assert_eq!(trade.instrument_id, "AAPL.US");
            }
            trades_seen += decoded.trades.len();
        }
        assert_eq!(trades_seen, 1);
    }
}
