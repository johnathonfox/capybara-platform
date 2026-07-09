//! Coinbase Exchange `ticker` channel frames, normalized to the canonical
//! `Quote` wire type (`Source::Coinbase`).
//!
//! TODO: confirm exact fields against live frames (R5 smoke). This shape is
//! documented from Coinbase's public `ticker` channel spec, not captured from
//! a live socket yet.

use serde::Deserialize;
use serde_json::value::RawValue;

use contracts::proto::market::{Quote, Source};
use contracts::registry::Registry;

use crate::decimal::money_string;
use crate::quote_error::QuoteParseError;
use crate::time::rfc3339_to_unix_ns;

/// The venue key these frames resolve against in the instrument registry.
const VENUE: &str = "coinbase";

/// Just enough of a Coinbase frame to tell a `ticker` update apart from any
/// other channel message (subscription acks, heartbeats, `l2update`, etc.)
/// before committing to the full shape.
#[derive(Deserialize)]
struct Tag<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
}

/// A `ticker` channel message. `best_bid`/`best_ask`/sizes arrive as quoted
/// strings; held as raw JSON so they never pass through f64 before
/// validation into decimals.
#[derive(Debug, Deserialize)]
struct CoinbaseTicker<'a> {
    sequence: u64,
    product_id: String,
    #[serde(borrow)]
    best_bid: &'a RawValue,
    #[serde(borrow)]
    best_bid_size: &'a RawValue,
    #[serde(borrow)]
    best_ask: &'a RawValue,
    #[serde(borrow)]
    best_ask_size: &'a RawValue,
    time: String,
}

/// Parse one Coinbase `ticker` channel message into the canonical [`Quote`]
/// wire type. Returns `Ok(None)` for non-`ticker` channel messages and for a
/// `product_id` not in the registry; `Err` for a frame that fails to parse.
pub fn parse_quote(
    text: &str,
    registry: &Registry,
    ts_recv_ns: i64,
) -> Result<Option<Quote>, QuoteParseError> {
    let tag: Tag = serde_json::from_str(text)?;
    if tag.kind != "ticker" {
        return Ok(None);
    }
    let frame: CoinbaseTicker = serde_json::from_str(text)?;
    let Some(instrument_id) = registry.resolve(VENUE, &frame.product_id) else {
        return Ok(None);
    };
    Ok(Some(Quote {
        instrument_id: instrument_id.to_string(),
        source: Source::Coinbase as i32,
        ts_event_ns: rfc3339_to_unix_ns(&frame.time)?,
        ts_recv_ns,
        bid_px: money_string(frame.best_bid)?,
        bid_sz: money_string(frame.best_bid_size)?,
        ask_px: money_string(frame.best_ask)?,
        ask_sz: money_string(frame.best_ask_size)?,
        seq: frame.sequence,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry() -> Registry {
        Registry::load_default().unwrap()
    }

    // Representative Coinbase `ticker` frame. Distinct bid/ask px/sz values so
    // a field transposition fails the test.
    const BTC_TICKER: &str = r#"{"type":"ticker","sequence":7,"product_id":"BTC-USD","price":"50000.00","best_bid":"49999.50","best_bid_size":"1.20000000","best_ask":"50000.50","best_ask_size":"0.80000000","time":"2024-06-01T12:00:00.123456Z"}"#;

    #[test]
    fn normalizes_a_ticker_to_canonical_quote_fields() {
        let quote = parse_quote(BTC_TICKER, &registry(), 1_717_243_200_500_000_000)
            .unwrap()
            .unwrap();
        assert_eq!(quote.instrument_id, "BTC-USD.X");
        assert_eq!(quote.source, Source::Coinbase as i32);
        assert_eq!(quote.ts_event_ns, 1_717_243_200_123_456_000);
        assert_eq!(quote.ts_recv_ns, 1_717_243_200_500_000_000);
        assert_eq!(quote.bid_px, "49999.50");
        assert_eq!(quote.bid_sz, "1.20000000");
        assert_eq!(quote.ask_px, "50000.50");
        assert_eq!(quote.ask_sz, "0.80000000");
        assert_eq!(quote.seq, 7);
    }

    #[test]
    fn unknown_symbol_is_skipped_not_errored() {
        let frame = r#"{"type":"ticker","sequence":1,"product_id":"DOGE-USD","price":"1","best_bid":"0.9","best_bid_size":"1","best_ask":"1.1","best_ask_size":"1","time":"2024-06-01T12:00:00Z"}"#;
        assert!(parse_quote(frame, &registry(), 0).unwrap().is_none());
    }

    #[test]
    fn non_ticker_channel_message_is_skipped_not_errored() {
        let frame =
            r#"{"type":"subscriptions","channels":[{"name":"ticker","product_ids":["BTC-USD"]}]}"#;
        assert!(parse_quote(frame, &registry(), 0).unwrap().is_none());
    }

    #[test]
    fn malformed_frame_is_an_error() {
        assert!(parse_quote("not json", &registry(), 0).is_err());
    }
}
