//! Kraken WebSocket v2 `ticker` channel frames, normalized to the canonical
//! `Quote` wire type (`Source::Kraken`).
//!
//! TODO: confirm exact fields against live frames (R5 smoke). This shape is
//! documented from Kraken's public v2 `ticker` channel spec, not captured
//! from a live socket yet. Kraken sends `bid`/`ask`/sizes as JSON NUMBERS
//! (unlike Coinbase/Binance's quoted strings), so every money field here MUST
//! go through `RawValue` + `money_string` — never `as f64`/`.as_f64()`.

use serde::Deserialize;
use serde_json::value::RawValue;

use contracts::proto::market::{Quote, Source};
use contracts::registry::Registry;

use crate::decimal::money_string;
use crate::quote_error::QuoteParseError;

/// The venue key these frames resolve against in the instrument registry.
const VENUE: &str = "kraken";

/// Just enough of a frame to tell a `ticker` channel update apart from any
/// other channel (`heartbeat`, `status`, subscription acks) before
/// committing to the full shape.
#[derive(Deserialize)]
struct ChannelTag<'a> {
    channel: &'a str,
}

/// A v2 `ticker` channel message: `channel`/`type` envelope plus a `data`
/// array. A single-symbol subscription yields one element; only the first is
/// handled here (see module docs — confirm multi-symbol behavior at R5).
#[derive(Debug, Deserialize)]
struct KrakenTickerFrame<'a> {
    #[serde(borrow)]
    data: Vec<KrakenTickerData<'a>>,
}

/// One symbol's ticker snapshot. `bid`/`bid_qty`/`ask`/`ask_qty` are JSON
/// number tokens, held as raw JSON so they never pass through f64 before
/// validation into decimals.
#[derive(Debug, Deserialize)]
struct KrakenTickerData<'a> {
    symbol: String,
    #[serde(borrow)]
    bid: &'a RawValue,
    #[serde(borrow)]
    bid_qty: &'a RawValue,
    #[serde(borrow)]
    ask: &'a RawValue,
    #[serde(borrow)]
    ask_qty: &'a RawValue,
}

/// Parse one Kraken v2 `ticker` channel message into the canonical [`Quote`]
/// wire type. Returns `Ok(None)` for non-`ticker` channel messages, for an
/// empty `data` array, and for a symbol not in the registry; `Err` for a
/// frame that fails to parse. Kraken's v2 ticker carries no timestamp, so
/// `ts_event_ns` is set to `ts_recv_ns`, and there is no sequence field, so
/// `seq` is always 0.
pub fn parse_quote(
    text: &str,
    registry: &Registry,
    ts_recv_ns: i64,
) -> Result<Option<Quote>, QuoteParseError> {
    let tag: ChannelTag = serde_json::from_str(text)?;
    if tag.channel != "ticker" {
        return Ok(None);
    }
    let frame: KrakenTickerFrame = serde_json::from_str(text)?;
    let Some(data) = frame.data.first() else {
        return Ok(None);
    };
    let Some(instrument_id) = registry.resolve(VENUE, &data.symbol) else {
        return Ok(None);
    };
    Ok(Some(Quote {
        instrument_id: instrument_id.to_string(),
        source: Source::Kraken as i32,
        ts_event_ns: ts_recv_ns,
        ts_recv_ns,
        bid_px: money_string(data.bid)?,
        bid_sz: money_string(data.bid_qty)?,
        ask_px: money_string(data.ask)?,
        ask_sz: money_string(data.ask_qty)?,
        seq: 0,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry() -> Registry {
        Registry::load_default().unwrap()
    }

    // Representative Kraken v2 `ticker` frame. NOTE: the registry's kraken
    // venue symbol for BTC-USD.X is "XBT/USD" (contracts/registry/
    // instruments.yaml), not "BTC/USD" — Kraken's classic REST/WS v1 API uses
    // XBT for bitcoin; confirm against a live v2 capture at R5 whether v2
    // actually emits "BTC/USD" instead, in which case the registry entry
    // needs updating. Distinct bid/ask px/sz values so a field transposition
    // fails the test.
    const BTC_TICKER: &str = r#"{"channel":"ticker","type":"update","data":[{"symbol":"XBT/USD","bid":49999.5,"bid_qty":1.2,"ask":50000.5,"ask_qty":0.8,"last":50000.0}]}"#;

    #[test]
    fn normalizes_a_ticker_to_canonical_quote_fields() {
        let quote = parse_quote(BTC_TICKER, &registry(), 1_717_243_200_500_000_000)
            .unwrap()
            .unwrap();
        assert_eq!(quote.instrument_id, "BTC-USD.X");
        assert_eq!(quote.source, Source::Kraken as i32);
        // No vendor timestamp: ts_event_ns falls back to ts_recv_ns.
        assert_eq!(quote.ts_event_ns, 1_717_243_200_500_000_000);
        assert_eq!(quote.ts_recv_ns, 1_717_243_200_500_000_000);
        assert_eq!(quote.seq, 0);
    }

    #[test]
    fn json_number_money_is_preserved_exactly_not_via_f64() {
        // High-precision values (13-15 significant digits) that a naive
        // `.as_f64().to_string()` path would corrupt/round at crypto
        // magnitudes — unlike 49999.5/1.2, which round-trip losslessly
        // through f64 and so wouldn't catch such a regression.
        let frame = r#"{"channel":"ticker","type":"update","data":[{"symbol":"XBT/USD","bid":49999.123456789,"bid_qty":1.234567891234,"ask":50000.987654321,"ask_qty":0.876543219876,"last":50000.0}]}"#;
        let quote = parse_quote(frame, &registry(), 0).unwrap().unwrap();
        // Emitted strings must equal the exact source tokens verbatim (via
        // RawValue + money_string) — any f64 round-trip would corrupt them.
        assert_eq!(quote.bid_px, "49999.123456789");
        assert_eq!(quote.bid_sz, "1.234567891234");
        assert_eq!(quote.ask_px, "50000.987654321");
        assert_eq!(quote.ask_sz, "0.876543219876");
    }

    #[test]
    fn unknown_symbol_is_skipped_not_errored() {
        let frame = r#"{"channel":"ticker","type":"update","data":[{"symbol":"DOGE/USD","bid":1,"bid_qty":1,"ask":1,"ask_qty":1,"last":1}]}"#;
        assert!(parse_quote(frame, &registry(), 0).unwrap().is_none());
    }

    #[test]
    fn non_ticker_channel_message_is_skipped_not_errored() {
        let frame = r#"{"channel":"heartbeat"}"#;
        assert!(parse_quote(frame, &registry(), 0).unwrap().is_none());
    }

    #[test]
    fn malformed_frame_is_an_error() {
        assert!(parse_quote("not json", &registry(), 0).is_err());
    }
}
