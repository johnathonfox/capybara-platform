//! Golden replay test — the Phase 1 milestone: replaying a recorded day
//! yields byte-identical candles every run.
//!
//! Replays the committed REAL capture (`tests/fixtures/alpaca_iex_trades.ndjson`,
//! genuine Alpaca IEX wire frames — see `PROVENANCE.md`) through the SAME
//! decode path the live feed handler uses (`marketdata::alpaca::decode_trade_batch`)
//! and the SAME deterministic aggregator (`marketdata::bars::Aggregator`), then
//! asserts the emitted 1-minute bars byte-match a committed golden
//! (`tests/fixtures/expected_bars.json`). Runs fully offline — no broker, no
//! network — so it's part of `cargo test --workspace` and runs in CI.
//!
//! Regenerate the golden after a legitimate pipeline change:
//! `GOLDEN_UPDATE=1 cargo test -p replay --test golden_replay`

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use contracts::proto::market::{Bar, Source};
use contracts::registry::Registry;
use marketdata::alpaca::decode_trade_batch;
use marketdata::bars::Aggregator;
use marketdata::capture::CapturedFrame;

/// Serializable mirror of `Bar` (prost types have no `Serialize`). Money
/// fields stay the decimal strings the pipeline already produces — never
/// floats.
#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct BarView {
    instrument_id: String,
    span: String,
    ts_open_ns: i64,
    open: String,
    high: String,
    low: String,
    close: String,
    volume: String,
    trade_count: u64,
    source: i32,
}

impl From<Bar> for BarView {
    fn from(bar: Bar) -> Self {
        Self {
            instrument_id: bar.instrument_id,
            span: bar.span,
            ts_open_ns: bar.ts_open_ns,
            open: bar.open,
            high: bar.high,
            low: bar.low,
            close: bar.close,
            volume: bar.volume,
            trade_count: bar.trade_count,
            source: bar.source,
        }
    }
}

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// Replay the committed capture through the shared decoder + aggregator and
/// return the resulting bars, sorted deterministically.
fn replay_fixture_to_bars() -> Vec<BarView> {
    let registry = Registry::load_default().expect("load default registry");
    let mut aggregator = Aggregator::new();
    let mut bars: Vec<Bar> = Vec::new();

    let raw = fs::read_to_string(fixture_path("alpaca_iex_trades.ndjson"))
        .expect("read golden replay fixture");

    for line in raw.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let frame =
            CapturedFrame::from_ndjson_line(line).expect("parse CapturedFrame from fixture line");
        if frame.source != "alpaca" {
            continue;
        }

        // Fixture is tagged "alpaca" (equity SIP tape) — the golden must stay
        // byte-identical, so this reproduces the ORIGINAL AlpacaSip provenance
        // rather than a crypto tag this fixture never carries.
        let decoded = decode_trade_batch(
            &frame.payload,
            &registry,
            frame.ts_recv_ns,
            Source::AlpacaSip as i32,
        );
        for trade in &decoded.trades {
            if let Some(bar) = aggregator.observe(trade).expect("aggregator observe") {
                bars.push(bar);
            }
        }
    }

    bars.extend(aggregator.drain());

    bars.sort_by(|a, b| {
        (a.ts_open_ns, &a.instrument_id, &a.span, a.source).cmp(&(
            b.ts_open_ns,
            &b.instrument_id,
            &b.span,
            b.source,
        ))
    });

    bars.into_iter().map(BarView::from).collect()
}

#[test]
fn replaying_the_captured_day_yields_byte_identical_candles() {
    let bars = replay_fixture_to_bars();

    // A silently-broken decode that yields zero bars must fail loudly.
    assert!(!bars.is_empty(), "replay produced no bars at all");
    assert!(
        bars.iter().any(|b| b.instrument_id == "AAPL.US"),
        "expected AAPL.US bars in replay output"
    );
    assert!(
        bars.iter().any(|b| b.instrument_id == "SPY.US"),
        "expected SPY.US bars in replay output"
    );

    let actual_json = serde_json::to_string_pretty(&bars).expect("serialize bars");
    let golden_path = fixture_path("expected_bars.json");

    if std::env::var_os("GOLDEN_UPDATE").is_some() {
        fs::write(&golden_path, format!("{actual_json}\n")).expect("write golden fixture");
        return;
    }

    let expected_json = fs::read_to_string(&golden_path).unwrap_or_else(|err| {
        panic!(
            "reading golden fixture {}: {err}; regenerate with GOLDEN_UPDATE=1",
            golden_path.display()
        )
    });

    assert_eq!(
        actual_json.trim_end(),
        expected_json.trim_end(),
        "golden mismatch; if the pipeline legitimately changed, regenerate with GOLDEN_UPDATE=1"
    );
}
