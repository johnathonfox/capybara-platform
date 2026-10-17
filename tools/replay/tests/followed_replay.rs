//! Followed equities through the real wire frames (DECISIONS 23, #260).
//!
//! The committed capture (`tests/fixtures/alpaca_iex_trades.ndjson`, genuine
//! Alpaca IEX frames, see `PROVENANCE.md`) is replayed UNMODIFIED through
//! `decode_trade_batch_with` under a registry that does not hold AAPL, with
//! AAPL followed. A followed equity's prints must come out exactly as a
//! registry equity's do, under the same `SYM.US` id: the bars, the gap
//! tracker and every consumer downstream cannot tell them apart. Without the
//! followed set the same frames are unknown, as before.
//!
//! No hand-written frame: only the registry the frames are read against is
//! narrowed, never the wire bytes.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use contracts::proto::market::{Source, Trade};
use contracts::registry::Registry;
use marketdata::alpaca::{decode_trade_batch, decode_trade_batch_with, Resolver};
use marketdata::capture::CapturedFrame;

/// The production registry's SPY entry, and nothing else: AAPL is not a
/// registry instrument here.
const SPY_ONLY: &str = r#"
instruments:
  - id: SPY.US
    asset_class: us_equity
    venues:
      alpaca: { symbol: SPY }
"#;

/// Every captured trade decoded under `resolve`, plus the unknown count.
fn replay(resolve: impl Fn(&str, i64) -> marketdata::alpaca::BatchDecode) -> (Vec<Trade>, u64) {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/alpaca_iex_trades.ndjson");
    let raw = fs::read_to_string(path).expect("read capture");
    let (mut trades, mut unknown) = (Vec::new(), 0);
    for line in raw.lines().filter(|l| !l.trim().is_empty()) {
        let frame = CapturedFrame::from_ndjson_line(line).expect("captured frame");
        let decoded = resolve(&frame.payload, frame.ts_recv_ns);
        trades.extend(decoded.trades);
        unknown += decoded.unknown;
    }
    (trades, unknown)
}

fn of<'a>(trades: &'a [Trade], id: &str) -> Vec<&'a Trade> {
    trades.iter().filter(|t| t.instrument_id == id).collect()
}

#[test]
fn a_followed_equitys_captured_prints_decode_exactly_as_a_registry_equitys() {
    let source = Source::AlpacaSip as i32;
    let full = Registry::load_default().unwrap();
    let (registry_trades, registry_unknown) =
        replay(|text, ts| decode_trade_batch(text, &full, ts, source));
    assert_eq!(registry_unknown, 0);

    let narrow = Registry::from_yaml(SPY_ONLY).unwrap();
    let followed: BTreeSet<String> = ["AAPL".to_string()].into();
    let (followed_trades, followed_unknown) = replay(|text, ts| {
        decode_trade_batch_with(
            text,
            Resolver::with_followed(&narrow, &followed),
            ts,
            source,
        )
    });
    assert_eq!(
        followed_unknown, 0,
        "every AAPL print resolves through the set"
    );

    // PROVENANCE.md: 131 AAPL prints and 158 SPY prints.
    let (reg_aapl, fol_aapl) = (
        of(&registry_trades, "AAPL.US"),
        of(&followed_trades, "AAPL.US"),
    );
    assert_eq!(reg_aapl.len(), 131);
    assert_eq!(
        fol_aapl, reg_aapl,
        "same id, price, size, seq, exchange, tape, conditions"
    );
    assert_eq!(
        of(&followed_trades, "SPY.US"),
        of(&registry_trades, "SPY.US")
    );
    assert_eq!(followed_trades.len(), 131 + 158);
}

#[test]
fn the_same_frames_without_the_followed_set_are_unknown_as_before() {
    let source = Source::AlpacaSip as i32;
    let narrow = Registry::from_yaml(SPY_ONLY).unwrap();
    let (trades, unknown) = replay(|text, ts| decode_trade_batch(text, &narrow, ts, source));
    assert_eq!(unknown, 131, "AAPL is neither registered nor followed");
    assert!(trades.iter().all(|t| t.instrument_id == "SPY.US"));
    assert_eq!(trades.len(), 158);
}
