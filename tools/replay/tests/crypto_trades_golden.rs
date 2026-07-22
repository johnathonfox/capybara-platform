//! Golden decode test for the Alpaca crypto-trades feed. Replays a committed
//! REAL capture (`tests/fixtures/alpaca_crypto_trades.ndjson`, captured live
//! from `wss://stream.data.alpaca.markets/v1beta3/crypto/us` on 2026-07-22 —
//! see `tests/fixtures/PROVENANCE.md`) through the SAME decode path the live
//! crypto feed uses (`marketdata::alpaca::decode_trade_batch`), and asserts the
//! slashed venue symbols normalize to registry instrument ids with the crypto
//! source tag. Runs fully offline — no broker, no network.
//!
//! This is the LESSONS §1 discipline: a golden fixture captured from real wire
//! frames, never hand-written. It proves the crypto feed's frames decode as
//! designed (identical `{"T":"t",...}` shape as equities, `"BTC/USD"`→`BTC-USD.X`
//! via the `alpaca` registry venue) and carry `Source::AlpacaCrypto` provenance.

use std::fs;
use std::path::PathBuf;

use contracts::proto::market::Source;
use contracts::registry::Registry;
use marketdata::alpaca::decode_trade_batch;
use marketdata::capture::CapturedFrame;

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

#[test]
fn real_crypto_capture_decodes_to_registry_ids_with_alpaca_crypto_source() {
    let registry = Registry::load_default().expect("load instrument registry");
    let raw = fs::read_to_string(fixture_path("alpaca_crypto_trades.ndjson"))
        .expect("read crypto golden fixture");

    let mut trades = Vec::new();
    for line in raw.lines().filter(|l| !l.trim().is_empty()) {
        let frame =
            CapturedFrame::from_ndjson_line(line).expect("parse CapturedFrame from fixture line");
        // The crypto feed stamps Source::AlpacaCrypto — decode with that source,
        // exactly as `crypto_trades::run` does live.
        let decoded = decode_trade_batch(
            &frame.payload,
            &registry,
            frame.ts_recv_ns,
            Source::AlpacaCrypto as i32,
        );
        assert_eq!(decoded.unknown, 0, "every captured symbol must resolve");
        assert_eq!(decoded.malformed, 0, "no malformed crypto trade frames");
        trades.extend(decoded.trades);
    }

    // The captured session carried a BTC/USD and an ETH/USD trade.
    assert!(
        trades.iter().any(|t| t.instrument_id == "BTC-USD.X"),
        "expected a normalized BTC-USD.X trade, got {:?}",
        trades.iter().map(|t| &t.instrument_id).collect::<Vec<_>>()
    );
    assert!(
        trades.iter().any(|t| t.instrument_id == "ETH-USD.X"),
        "expected a normalized ETH-USD.X trade"
    );

    for trade in &trades {
        assert_eq!(
            trade.source,
            Source::AlpacaCrypto as i32,
            "crypto trades must carry AlpacaCrypto provenance"
        );
        // Money is a non-empty decimal string on the wire (never a float).
        assert!(!trade.price.is_empty() && trade.price.parse::<f64>().unwrap() > 0.0);
        assert!(!trade.size.is_empty());
        // Cardinal principle #5: every market message carries these.
        assert!(trade.ts_event_ns > 0 && trade.ts_recv_ns > 0);
    }
}
