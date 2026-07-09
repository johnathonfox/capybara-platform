//! Binance `bookTicker` stream frames, normalized to the canonical `Quote`
//! wire type (`Source::Binance`).
//!
//! TODO: confirm exact fields against live frames (R5 smoke). This shape is
//! documented from Binance's public `<symbol>@bookTicker` stream spec, not
//! captured from a live socket yet.

use serde::Deserialize;
use serde_json::value::RawValue;

use contracts::proto::market::{Quote, Source};
use contracts::registry::Registry;

use crate::decimal::money_string;
use crate::quote_error::QuoteParseError;

/// The venue key these frames resolve against in the instrument registry.
const VENUE: &str = "binance";

/// A `bookTicker` update. `b`/`B`/`a`/`A` arrive as quoted strings; held as
/// raw JSON so they never pass through f64 before validation into decimals.
/// No timestamp field — `ts_event_ns` is set to `ts_recv_ns` by the caller.
#[derive(Debug, Deserialize)]
struct BinanceBookTicker<'a> {
    u: u64,
    s: String,
    #[serde(borrow)]
    b: &'a RawValue,
    #[serde(borrow, rename = "B")]
    bid_sz: &'a RawValue,
    #[serde(borrow)]
    a: &'a RawValue,
    #[serde(borrow, rename = "A")]
    ask_sz: &'a RawValue,
}

/// Parse one Binance `bookTicker` message into the canonical [`Quote`] wire
/// type. Returns `Ok(None)` for a message that doesn't match the bookTicker
/// shape (subscription acks, etc.) and for a symbol not in the registry;
/// `Err` only for syntactically invalid JSON.
pub fn parse_quote(
    text: &str,
    registry: &Registry,
    ts_recv_ns: i64,
) -> Result<Option<Quote>, QuoteParseError> {
    // Reject syntactically invalid JSON outright. Anything that parses as
    // JSON but doesn't match the bookTicker shape (subscription acks, etc.)
    // is a control message we skip rather than error on.
    if let Err(err) = serde_json::from_str::<serde_json::Value>(text) {
        return Err(err.into());
    }
    let Ok(frame) = serde_json::from_str::<BinanceBookTicker>(text) else {
        return Ok(None);
    };
    let Some(instrument_id) = registry.resolve(VENUE, &frame.s) else {
        return Ok(None);
    };
    Ok(Some(Quote {
        instrument_id: instrument_id.to_string(),
        source: Source::Binance as i32,
        ts_event_ns: ts_recv_ns,
        ts_recv_ns,
        bid_px: money_string(frame.b)?,
        bid_sz: money_string(frame.bid_sz)?,
        ask_px: money_string(frame.a)?,
        ask_sz: money_string(frame.ask_sz)?,
        seq: frame.u,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry() -> Registry {
        Registry::load_default().unwrap()
    }

    // Representative Binance `bookTicker` frame. Distinct bid/ask px/sz
    // values so a field transposition fails the test.
    const BTC_BOOK_TICKER: &str = r#"{"u":400900217,"s":"BTCUSDT","b":"49999.50","B":"1.20000000","a":"50000.50","A":"0.80000000"}"#;

    #[test]
    fn normalizes_a_book_ticker_to_canonical_quote_fields() {
        let quote = parse_quote(BTC_BOOK_TICKER, &registry(), 1_717_243_200_500_000_000)
            .unwrap()
            .unwrap();
        assert_eq!(quote.instrument_id, "BTC-USD.X");
        assert_eq!(quote.source, Source::Binance as i32);
        // No vendor timestamp: ts_event_ns falls back to ts_recv_ns.
        assert_eq!(quote.ts_event_ns, 1_717_243_200_500_000_000);
        assert_eq!(quote.ts_recv_ns, 1_717_243_200_500_000_000);
        assert_eq!(quote.bid_px, "49999.50");
        assert_eq!(quote.bid_sz, "1.20000000");
        assert_eq!(quote.ask_px, "50000.50");
        assert_eq!(quote.ask_sz, "0.80000000");
        assert_eq!(quote.seq, 400900217);
    }

    #[test]
    fn unknown_symbol_is_skipped_not_errored() {
        let frame = r#"{"u":1,"s":"DOGEUSDT","b":"0.9","B":"1","a":"1.1","A":"1"}"#;
        assert!(parse_quote(frame, &registry(), 0).unwrap().is_none());
    }

    #[test]
    fn non_book_ticker_control_message_is_skipped_not_errored() {
        let frame = r#"{"result":null,"id":1}"#;
        assert!(parse_quote(frame, &registry(), 0).unwrap().is_none());
    }

    #[test]
    fn malformed_frame_is_an_error() {
        assert!(parse_quote("not json", &registry(), 0).is_err());
    }
}
