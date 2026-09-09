//! Does `alpaca-rs-client` parse the frames this platform ACTUALLY receives?
//!
//! The golden fixtures here are captured real wire frames, never hand-written
//! (CLAUDE.md: the old system's fabricated fixtures stayed green while real
//! frames failed). So the honest test of whether the library can replace the
//! hand-rolled parsers is to replay those exact bytes through its types and
//! check the values, not just that it deserializes.
//!
//! This is the gate on the migration: while it passes, swapping a hand-rolled
//! parser for the library's is a refactor. If it ever fails, it is a rewrite.

use rust_decimal::Decimal;
use std::str::FromStr;

const TRADE_UPDATES: &str =
    include_str!("../../../tools/replay/tests/fixtures/alpaca_trade_updates.ndjson");

/// One captured capture-file line: the envelope the recorder wrote.
#[derive(serde::Deserialize)]
struct Captured {
    payload: String,
}

/// The stream envelope Alpaca wraps each trading-stream message in.
#[derive(serde::Deserialize)]
struct StreamFrame {
    stream: String,
    data: serde_json::Value,
}

fn frames() -> Vec<serde_json::Value> {
    TRADE_UPDATES
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let c: Captured = serde_json::from_str(l).expect("capture envelope");
            let f: StreamFrame = serde_json::from_str(&c.payload).expect("stream frame");
            assert_eq!(f.stream, "trade_updates");
            f.data
        })
        .collect()
}

#[test]
fn every_captured_trade_update_parses_into_the_library_type() {
    let frames = frames();
    assert!(!frames.is_empty(), "the fixture must not be empty");
    for (i, data) in frames.iter().enumerate() {
        let parsed: Result<alpaca_rs_client::stream::trading::TradeUpdate, _> =
            serde_json::from_value(data.clone());
        assert!(
            parsed.is_ok(),
            "frame {i} failed to parse into alpaca_rs_client::TradeUpdate: {:?}\nframe: {}",
            parsed.err(),
            serde_json::to_string(data).unwrap_or_default()
        );
    }
}

/// Values, not just shape. Money and quantity arrive as QUOTED STRINGS from
/// Alpaca and must land as decimals — the whole point of principle 4. A parser
/// that accepted the frame but produced a float would pass a shape-only test.
#[test]
fn the_first_frame_decodes_to_the_values_the_platform_depends_on() {
    let data = &frames()[0];
    let u: alpaca_rs_client::stream::trading::TradeUpdate =
        serde_json::from_value(data.clone()).expect("first frame parses");

    assert_eq!(u.order.symbol, "AAPL");
    assert_eq!(u.order.client_order_id, "cap-eq-mkt-1");
    assert_eq!(u.order.id, "e3f641bb-4f62-49e1-b374-3dc84444df9c");
    assert_eq!(u.order.qty, Some(Decimal::from_str("1").unwrap()));
    assert_eq!(u.order.filled_qty, Some(Decimal::from_str("0").unwrap()));
    assert_eq!(u.order.filled_avg_price, None);
}
