//! Kraken WebSocket v2 `ticker` channel frames, normalized to the canonical
//! `Quote` wire type (`Source::Kraken`).
//!
//! CONFIRMED against live frames from `wss://ws.kraken.com/v2` on 2026-08-11;
//! the fixtures in the test module are that capture, verbatim. This shape was
//! previously documented from Kraken's published v2 spec and never captured,
//! and two things it asserted turned out to be wrong: the venue symbol for
//! bitcoin (v2 rejects `XBT/USD`, it is `BTC/USD` — see the registry entry)
//! and the claim that every frame carries a top-level `channel` (request
//! responses do not — see [`ChannelTag`]).
//!
//! Kraken sends `bid`/`ask`/sizes as JSON NUMBERS (unlike Coinbase/Binance's
//! quoted strings), so every money field here MUST go through `RawValue` +
//! `money_string` — never `as f64`/`.as_f64()`.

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
///
/// `channel` is OPTIONAL, and that is not defensive padding — Kraken's
/// request/response frames genuinely have no top-level `channel` at all. Both
/// of these are ordinary traffic on a healthy socket (captured live
/// 2026-08-11):
///
/// ```text
/// {"method":"subscribe","result":{"channel":"ticker",...},"success":true,...}
/// {"error":"Currency pair not supported XBT/USD","method":"subscribe",...}
/// ```
///
/// With a required `&str` field, serde failed both with "missing field
/// `channel`", `?` turned that into `Err`, and the feed logged a "quote parse
/// error" for every subscription it made — burying the *second* frame, which
/// is the one that says the subscription was rejected outright.
///
/// Note the ack nests a `channel` INSIDE `result`; only the top level is read
/// here, so it correctly does not masquerade as a ticker frame.
#[derive(Deserialize)]
struct ChannelTag<'a> {
    #[serde(borrow, default)]
    channel: Option<&'a str>,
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
    /// Venue event time, RFC3339 (e.g. `2026-08-12T12:17:24.344949Z`).
    ///
    /// Optional here but present on every ticker frame in the live capture —
    /// both `snapshot` and `update` types. It is optional only so a frame that
    /// somehow lacks it degrades to the receive clock rather than being
    /// rejected outright: a quote with no venue timestamp is a worse quote, not
    /// an invalid one.
    #[serde(default, borrow)]
    timestamp: Option<&'a str>,
}

/// Parse one Kraken v2 `ticker` channel message into the canonical [`Quote`]
/// wire type. Returns `Ok(None)` for non-`ticker` channel messages, for an
/// empty `data` array, and for a symbol not in the registry; `Err` for a
/// frame that fails to parse. `ts_event_ns` is the frame's own `timestamp`
/// when present (it is, on every captured ticker frame), falling back to
/// `ts_recv_ns`. There is no sequence field, so `seq` is always 0.
pub fn parse_quote(
    text: &str,
    registry: &Registry,
    ts_recv_ns: i64,
) -> Result<Option<Quote>, QuoteParseError> {
    let tag: ChannelTag = serde_json::from_str(text)?;
    // No top-level `channel` at all = a request/response frame (subscribe ack,
    // subscribe error), not a channel message. Skipped, not an error.
    if tag.channel != Some("ticker") {
        return Ok(None);
    }
    let frame: KrakenTickerFrame = serde_json::from_str(text)?;
    let Some(data) = frame.data.first() else {
        return Ok(None);
    };
    let Some(instrument_id) = registry.resolve(VENUE, &data.symbol) else {
        return Ok(None);
    };
    // Venue event time when the frame carries one, receive time otherwise.
    //
    // This used to be unconditionally `ts_recv_ns`, on the belief that "Kraken's
    // v2 ticker carries no timestamp". The live capture says otherwise, and the
    // cost of the mistake was quiet: `ts_event_ns == ts_recv_ns` makes vendor
    // latency compute as exactly zero for every Kraken quote, so the metric that
    // CLAUDE.md principle 5 says comes free was reporting a flat, confident lie.
    // Zero latency is not a plausible reading for a transatlantic WebSocket, but
    // nothing anywhere was in a position to notice.
    //
    // Falls back rather than erroring: an unparseable or absent timestamp costs
    // latency measurement for that one frame, which is not worth discarding a
    // usable quote over.
    let ts_event_ns = data
        .timestamp
        .and_then(|t| crate::time::rfc3339_to_unix_ns(t).ok())
        .unwrap_or(ts_recv_ns);
    Ok(Some(Quote {
        instrument_id: instrument_id.to_string(),
        source: Source::Kraken as i32,
        ts_event_ns,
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

    // CAPTURED VERBATIM from wss://ws.kraken.com/v2 on 2026-08-11, not
    // hand-written — including the trailing fields this parser ignores, so it
    // stays a real frame rather than a convenient subset.
    //
    // This replaces a fabricated fixture that used "XBT/USD" and an open
    // question in the comment above it ("confirm at R5 whether v2 actually
    // emits BTC/USD instead"). It does: the v2 socket rejects XBT/USD with
    // `{"error":"Currency pair not supported XBT/USD"}`. The invented fixture
    // passed for months precisely because it agreed with the equally invented
    // registry entry — the legacy lesson in CLAUDE.md, reproduced exactly.
    const BTC_TICKER: &str = r#"{"channel":"ticker","type":"snapshot","data":[{"symbol":"BTC/USD","bid":63593.5,"bid_qty":0.13013060,"ask":63593.6,"ask_qty":1.51406510,"last":63593.6,"volume":992.37040849,"vwap":63692.8,"low":63137.2,"high":64437.6,"change":-339.1,"change_pct":-0.53,"trades":38876,"timestamp":"2026-08-11T21:52:53.885206Z"}]}"#;

    // Also captured verbatim, same session. No top-level `channel` — the shape
    // that used to be reported as a parse error on every subscription.
    const SUBSCRIBE_ACK: &str = r#"{"method":"subscribe","result":{"channel":"ticker","event_trigger":"trades","snapshot":true,"symbol":"BTC/USD"},"success":true,"time_in":"2026-08-11T21:52:54.182507Z","time_out":"2026-08-11T21:52:54.182539Z"}"#;

    const SUBSCRIBE_ERROR: &str = r#"{"error":"Currency pair not supported XBT/USD","method":"subscribe","success":false,"symbol":"XBT/USD","time_in":"2026-08-11T21:52:12.662211Z","time_out":"2026-08-11T21:52:12.662248Z"}"#;

    #[test]
    fn normalizes_a_ticker_to_canonical_quote_fields() {
        let quote = parse_quote(BTC_TICKER, &registry(), 1_717_243_200_500_000_000)
            .unwrap()
            .unwrap();
        assert_eq!(quote.instrument_id, "BTC-USD.X");
        assert_eq!(quote.source, Source::Kraken as i32);
        // The fixture's own `"timestamp":"2026-08-11T21:52:53.885206Z"`, NOT the
        // receive clock. This assertion used to read `ts_event_ns ==
        // ts_recv_ns`, which is the shape that made vendor latency compute as
        // exactly zero for every Kraken quote.
        assert_eq!(quote.ts_event_ns, 1_786_485_173_885_206_000);
        assert_eq!(quote.ts_recv_ns, 1_717_243_200_500_000_000);
        assert_ne!(
            quote.ts_event_ns, quote.ts_recv_ns,
            "event and receive time must be distinguishable or latency is unmeasurable"
        );
        assert_eq!(quote.seq, 0);
    }

    /// A frame with no `timestamp` degrades to the receive clock rather than
    /// being rejected — latency for that frame is unknown, but the quote is
    /// still perfectly usable.
    #[test]
    fn a_frame_without_a_timestamp_falls_back_to_the_receive_clock() {
        let frame = r#"{"channel":"ticker","type":"update","data":[{"symbol":"BTC/USD","bid":1,"bid_qty":1,"ask":2,"ask_qty":1,"last":1}]}"#;
        let quote = parse_quote(frame, &registry(), 42).unwrap().unwrap();
        assert_eq!(quote.ts_event_ns, 42);
        assert_eq!(quote.ts_recv_ns, 42);
    }

    /// An unparseable timestamp must not discard an otherwise good quote.
    #[test]
    fn an_unparseable_timestamp_falls_back_rather_than_erroring() {
        let frame = r#"{"channel":"ticker","type":"update","data":[{"symbol":"BTC/USD","bid":1,"bid_qty":1,"ask":2,"ask_qty":1,"timestamp":"not-a-time"}]}"#;
        let quote = parse_quote(frame, &registry(), 7).unwrap().unwrap();
        assert_eq!(quote.ts_event_ns, 7);
    }

    #[test]
    fn json_number_money_is_preserved_exactly_not_via_f64() {
        // High-precision values (13-15 significant digits) that a naive
        // `.as_f64().to_string()` path would corrupt/round at crypto
        // magnitudes — unlike 49999.5/1.2, which round-trip losslessly
        // through f64 and so wouldn't catch such a regression.
        let frame = r#"{"channel":"ticker","type":"update","data":[{"symbol":"BTC/USD","bid":49999.123456789,"bid_qty":1.234567891234,"ask":50000.987654321,"ask_qty":0.876543219876,"last":50000.0}]}"#;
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
    fn request_response_frames_without_a_channel_are_skipped_not_errored() {
        // Both are normal traffic on a healthy socket, and neither has a
        // top-level `channel`. They used to hit serde's "missing field
        // `channel`" and surface as "quote parse error" once per subscription.
        assert!(parse_quote(SUBSCRIBE_ACK, &registry(), 0)
            .unwrap()
            .is_none());
        assert!(parse_quote(SUBSCRIBE_ERROR, &registry(), 0)
            .unwrap()
            .is_none());
    }

    #[test]
    fn the_ack_does_not_masquerade_as_a_ticker_via_its_nested_channel() {
        // SUBSCRIBE_ACK contains `"channel":"ticker"` nested inside `result`.
        // Only the top level may be consulted; a parser that searched the
        // whole frame would treat an ack as market data.
        assert!(SUBSCRIBE_ACK.contains(r#""channel":"ticker""#));
        assert!(parse_quote(SUBSCRIBE_ACK, &registry(), 0)
            .unwrap()
            .is_none());
    }

    #[test]
    fn the_registry_kraken_symbol_is_the_one_v2_accepts() {
        // Guards the XBT/USD -> BTC/USD correction. The live v2 socket answers
        // a subscription for XBT/USD with "Currency pair not supported", so a
        // regression here silently costs the quorum that produces crypto mids.
        let reg = registry();
        assert_eq!(reg.resolve(VENUE, "BTC/USD"), Some("BTC-USD.X"));
        assert_eq!(reg.resolve(VENUE, "XBT/USD"), None);
    }

    #[test]
    fn malformed_frame_is_an_error() {
        assert!(parse_quote("not json", &registry(), 0).is_err());
    }
}
