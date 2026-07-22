//! Alpaca market-data v2 stream frames and their normalization to canonical
//! wire types. Only trades are handled in phase 1 (equities IEX feed → the
//! `Trade` type on `md.trades.v1`).
//!
//! Vendor frames are parsed leniently: Alpaca adds fields (exchange, conditions,
//! tape) we don't need, and serde ignores unknown keys by default. Strictness is
//! reserved for the strategy spec (CLAUDE.md).

use serde::Deserialize;
use serde_json::value::RawValue;
use thiserror::Error;

use contracts::proto::market::Trade;
use contracts::registry::Registry;

use crate::decimal::{money_string, MoneyError};
use crate::time::{rfc3339_to_unix_ns, TimeError};

/// The venue key these frames resolve against in the instrument registry.
const VENUE: &str = "alpaca";

/// One trade message (`"T":"t"`) from Alpaca's market-data v2 stream. `price`
/// and `size` are held as raw JSON so they never pass through f64 before we
/// validate them into decimals.
#[derive(Debug, Deserialize)]
pub struct AlpacaTrade<'a> {
    #[serde(rename = "S")]
    pub symbol: String,
    #[serde(rename = "p", borrow)]
    pub price: &'a RawValue,
    #[serde(rename = "s", borrow)]
    pub size: &'a RawValue,
    #[serde(rename = "t")]
    pub timestamp: String,
    #[serde(rename = "i")]
    pub trade_id: u64,
}

/// A trade frame was structurally valid but a field could not be normalized.
#[derive(Debug, Error)]
pub enum NormalizeError {
    #[error(transparent)]
    Money(#[from] MoneyError),
    #[error(transparent)]
    Time(#[from] TimeError),
}

/// A REST trades response body (`GET /v2/stocks/{symbol}/trades`) was not
/// parseable JSON, or didn't match the expected top-level shape (missing
/// `symbol`/`trades`). This is a whole-body failure — the caller has nothing
/// to backfill from this page. Per-element failures within an otherwise-valid
/// body are NOT represented here; see [`RestTrades::malformed`].
#[derive(Debug, Error)]
#[error("malformed REST trades body: {0}")]
pub struct RestParseError(#[from] serde_json::Error);

// TODO: confirm exact REST fields against a live response.
/// One element of the top-level `trades` array in a REST trades response.
/// Same money-as-JSON-number shape as the stream frame, but no `S` (the venue
/// symbol is top-level in the REST body, not per-trade).
#[derive(Debug, Deserialize)]
struct RestTrade<'a> {
    #[serde(rename = "t")]
    timestamp: String,
    #[serde(rename = "p", borrow)]
    price: &'a RawValue,
    #[serde(rename = "s", borrow)]
    size: &'a RawValue,
    #[serde(rename = "i")]
    trade_id: u64,
}

/// Top-level shape of `GET /v2/stocks/{symbol}/trades`: a venue symbol shared
/// by every element of `trades`, plus an optional pagination token we don't
/// need here (the caller drives pagination; this function normalizes one
/// page).
#[derive(Debug, Deserialize)]
struct RestTradesBody<'a> {
    symbol: String,
    #[serde(borrow)]
    trades: Vec<RestTrade<'a>>,
}

/// Result of parsing one REST trades page: the normalized trades plus a count
/// of elements that were dropped because they failed to normalize. Mirrors
/// [`BatchDecode`] so REST backfill and stream decode report drops the same
/// way instead of one silently swallowing them.
#[derive(Debug, Default, PartialEq)]
pub struct RestTrades {
    pub trades: Vec<Trade>,
    /// Elements of the `trades` array whose price/size/timestamp failed to
    /// normalize (`money_string` or `rfc3339_to_unix_ns` returned `Err`).
    /// Each one is counted here rather than dropped with no signal.
    pub malformed: u64,
}

/// Parse and normalize an Alpaca REST trades response body into canonical
/// [`Trade`]s, using the SAME decimal/time helpers as the stream normalizer
/// (`money_string`, `rfc3339_to_unix_ns`) so backfilled trades are
/// bit-identical in shape to streamed ones.
///
/// The venue symbol lives at the top level of the body (not per-trade); it's
/// resolved once. An unknown symbol yields `Ok(RestTrades::default())` —
/// nothing to backfill for an instrument we don't track. A structurally
/// unparseable body (bad JSON, missing `symbol`/`trades`) is an `Err`; a
/// malformed trade element within an otherwise-valid body is skipped and
/// counted in `RestTrades::malformed` rather than failing the whole page.
/// `source` is stamped verbatim onto every produced `Trade` (REST backfill is
/// equity-only today, so callers pass `Source::AlpacaSip`).
pub fn parse_rest_trades(
    body: &str,
    registry: &Registry,
    ts_recv_ns: i64,
    source: i32,
) -> Result<RestTrades, RestParseError> {
    let parsed: RestTradesBody = serde_json::from_str(body)?;
    let Some(instrument_id) = registry.resolve(VENUE, &parsed.symbol) else {
        return Ok(RestTrades::default());
    };
    let mut result = RestTrades {
        trades: Vec::with_capacity(parsed.trades.len()),
        malformed: 0,
    };
    for trade in &parsed.trades {
        let Ok(price) = money_string(trade.price) else {
            result.malformed += 1;
            continue;
        };
        let Ok(size) = money_string(trade.size) else {
            result.malformed += 1;
            continue;
        };
        let Ok(ts_event_ns) = rfc3339_to_unix_ns(&trade.timestamp) else {
            result.malformed += 1;
            continue;
        };
        result.trades.push(Trade {
            instrument_id: instrument_id.to_string(),
            source,
            ts_event_ns,
            ts_recv_ns,
            price,
            size,
            seq: trade.trade_id,
        });
    }
    Ok(result)
}

/// Result of decoding one raw stream/capture batch: the normalized trades plus
/// counts of the two ways an element can be skipped instead of produced.
#[derive(Debug, Default, PartialEq)]
pub struct BatchDecode {
    pub trades: Vec<Trade>,
    /// Elements tagged `T=="t"` whose venue symbol wasn't in the registry.
    pub unknown: u64,
    /// Elements tagged `T=="t"` that failed to parse or normalize, plus 1 if
    /// the whole batch wasn't a parseable JSON array.
    pub malformed: u64,
    /// Raw JSON text of elements tagged `T=="error"` (e.g. connection-limit
    /// exceeded, auth rejected mid-stream). The caller logs/alerts on these;
    /// this normalizer stays pure and only surfaces them.
    pub errors: Vec<String>,
}

/// Decode a raw batch frame (a JSON array of tagged messages, the shape both
/// the live stream and captured replay share) into normalized trades. This is
/// the one normalizer: the live feed handler and `tools/replay` both call it,
/// so replay reproduces identical trades from identical wire bytes.
///
/// Non-`"t"` control frames (success/subscription acks) are skipped silently —
/// the caller only cares about trades here. `"error"` frames are the
/// exception: their raw text is collected into `errors` so the caller can log
/// and alert on them (an in-stream error, e.g. connection-limit exceeded, is
/// operator-visible even though it isn't a trade). An unparseable array
/// counts as a single `malformed`, with no trades. `source` is stamped
/// verbatim onto every produced `Trade` so the equity and crypto feeds (both
/// callers of this shared decoder) can tag their own provenance.
pub fn decode_trade_batch(
    text: &str,
    registry: &Registry,
    ts_recv_ns: i64,
    source: i32,
) -> BatchDecode {
    let mut result = BatchDecode::default();
    let batch: Vec<&RawValue> = match serde_json::from_str(text) {
        Ok(batch) => batch,
        Err(_) => {
            result.malformed = 1;
            return result;
        }
    };
    for raw in batch {
        // An element whose tag itself doesn't parse is skipped silently, same
        // as any other non-"t" control frame — it isn't a trade we dropped.
        let Ok(Tag { t }) = serde_json::from_str::<Tag>(raw.get()) else {
            continue;
        };
        if t == "error" {
            result.errors.push(raw.get().to_string());
            continue;
        }
        if t != "t" {
            continue;
        }
        let frame: AlpacaTrade = match serde_json::from_str(raw.get()) {
            Ok(frame) => frame,
            Err(_) => {
                result.malformed += 1;
                continue;
            }
        };
        match normalize_trade(&frame, registry, ts_recv_ns, source) {
            Ok(Some(trade)) => result.trades.push(trade),
            Ok(None) => result.unknown += 1,
            Err(_) => result.malformed += 1,
        }
    }
    result
}

#[derive(Deserialize)]
struct Tag<'a> {
    #[serde(rename = "T")]
    t: &'a str,
}

/// Normalize an Alpaca trade into the canonical [`Trade`] wire type, resolving
/// the venue symbol through the registry and stamping our receive clock.
/// `ts_recv_ns` is the caller's read of the local clock when the frame
/// arrived. `source` is the caller-supplied provenance (`Source::AlpacaSip`
/// for the equities feed, `Source::AlpacaCrypto` for the crypto feed) stamped
/// verbatim onto the resulting `Trade` — this function stays feed-agnostic.
///
/// Returns `Ok(None)` when the venue symbol isn't in the registry: an unknown
/// symbol is a skip the caller counts and logs, not a hard error that should
/// tear down the stream.
pub fn normalize_trade(
    frame: &AlpacaTrade,
    registry: &Registry,
    ts_recv_ns: i64,
    source: i32,
) -> Result<Option<Trade>, NormalizeError> {
    let Some(instrument_id) = registry.resolve(VENUE, &frame.symbol) else {
        return Ok(None);
    };
    Ok(Some(Trade {
        instrument_id: instrument_id.to_string(),
        source,
        ts_event_ns: rfc3339_to_unix_ns(&frame.timestamp)?,
        ts_recv_ns,
        price: money_string(frame.price)?,
        size: money_string(frame.size)?,
        seq: frame.trade_id,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::proto::market::Source;

    fn registry() -> Registry {
        Registry::load_default().unwrap()
    }

    fn parse(json: &str) -> AlpacaTrade<'_> {
        serde_json::from_str(json).unwrap()
    }

    // A real-shape Alpaca v2 trade frame: price is a JSON number, size a number,
    // plus fields (x/c/z) we deliberately ignore.
    const AAPL_TRADE: &str = r#"{"T":"t","S":"AAPL","i":52983525029461,"x":"V","p":140.5,"s":10,"t":"2024-01-02T09:30:00.123456789Z","c":["@","I"],"z":"C"}"#;

    #[test]
    fn normalizes_a_trade_to_canonical_fields() {
        let frame = parse(AAPL_TRADE);
        let trade = normalize_trade(
            &frame,
            &registry(),
            1_704_187_800_500_000_000,
            Source::AlpacaSip as i32,
        )
        .unwrap()
        .unwrap();
        assert_eq!(trade.instrument_id, "AAPL.US");
        assert_eq!(trade.source, Source::AlpacaSip as i32);
        assert_eq!(trade.ts_event_ns, 1_704_187_800_123_456_789);
        assert_eq!(trade.ts_recv_ns, 1_704_187_800_500_000_000);
        assert_eq!(trade.price, "140.5");
        assert_eq!(trade.size, "10");
        assert_eq!(trade.seq, 52983525029461);
    }

    #[test]
    fn unknown_symbol_is_skipped_not_errored() {
        let frame =
            parse(r#"{"T":"t","S":"TSLA","i":1,"p":250.0,"s":5,"t":"2024-01-02T09:30:00Z"}"#);
        assert!(
            normalize_trade(&frame, &registry(), 0, Source::AlpacaSip as i32)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn quoted_string_price_is_accepted() {
        // Defensive: some Alpaca endpoints quote numerics; the normalizer must
        // handle a string price without float drift.
        let frame =
            parse(r#"{"T":"t","S":"SPY","i":7,"p":"475.30","s":"100","t":"2024-01-02T09:30:00Z"}"#);
        let trade = normalize_trade(&frame, &registry(), 0, Source::AlpacaSip as i32)
            .unwrap()
            .unwrap();
        assert_eq!(trade.instrument_id, "SPY.US");
        assert_eq!(trade.price, "475.30");
        assert_eq!(trade.size, "100");
    }

    #[test]
    fn decode_batch_splits_trades_unknown_and_malformed() {
        // A known trade (AAPL), an unknown-symbol trade (TSLA), a control
        // frame (skipped silently), and a malformed "t" element (size is not
        // a valid number).
        let batch = format!(
            r#"[{AAPL_TRADE},{{"T":"t","S":"TSLA","i":1,"p":250.0,"s":5,"t":"2024-01-02T09:30:00Z"}},{{"T":"success","msg":"connected"}},{{"T":"t","S":"AAPL","i":2,"p":140.5,"s":"not-a-number","t":"2024-01-02T09:30:00Z"}}]"#
        );
        let decoded = decode_trade_batch(
            &batch,
            &registry(),
            1_704_187_800_500_000_000,
            Source::AlpacaSip as i32,
        );
        assert_eq!(decoded.trades.len(), 1);
        assert_eq!(decoded.trades[0].instrument_id, "AAPL.US");
        assert_eq!(decoded.trades[0].ts_recv_ns, 1_704_187_800_500_000_000);
        assert_eq!(decoded.unknown, 1);
        assert_eq!(decoded.malformed, 1);
    }

    #[test]
    fn decode_batch_counts_unparseable_array_as_one_malformed() {
        let decoded = decode_trade_batch("not json", &registry(), 0, Source::AlpacaSip as i32);
        assert!(decoded.trades.is_empty());
        assert_eq!(decoded.unknown, 0);
        assert_eq!(decoded.malformed, 1);
    }

    #[test]
    fn decode_batch_skips_non_trade_control_frames() {
        let batch = r#"[{"T":"success","msg":"connected"},{"T":"subscription","trades":["AAPL"]}]"#;
        let decoded = decode_trade_batch(batch, &registry(), 0, Source::AlpacaSip as i32);
        assert!(decoded.trades.is_empty());
        assert_eq!(decoded.unknown, 0);
        assert_eq!(decoded.malformed, 0);
        assert!(decoded.errors.is_empty());
    }

    #[test]
    fn decode_batch_surfaces_mid_stream_error_frames() {
        // A mid-stream error (e.g. connection-limit exceeded) must not vanish:
        // it's neither a trade nor a silently-skipped control frame.
        let error_frame = r#"{"T":"error","code":407,"msg":"connection limit exceeded"}"#;
        let batch = format!("[{AAPL_TRADE},{error_frame}]");
        let decoded = decode_trade_batch(&batch, &registry(), 0, Source::AlpacaSip as i32);
        assert_eq!(decoded.trades.len(), 1);
        assert_eq!(decoded.unknown, 0);
        assert_eq!(decoded.malformed, 0);
        assert_eq!(decoded.errors.len(), 1);
        assert_eq!(decoded.errors[0], error_frame);
    }

    #[test]
    fn decode_batch_stamps_the_caller_supplied_source() {
        // The crypto feed decodes the exact same wire shape as equities but
        // must stamp Source::AlpacaCrypto instead of the default SIP tag —
        // decode_trade_batch is feed-agnostic; provenance is the caller's job.
        let batch = format!("[{AAPL_TRADE}]");
        let decoded = decode_trade_batch(&batch, &registry(), 0, Source::AlpacaCrypto as i32);
        assert_eq!(decoded.trades.len(), 1);
        assert_eq!(decoded.trades[0].source, Source::AlpacaCrypto as i32);
    }

    // Representative `GET /v2/stocks/{symbol}/trades` body: `symbol` is
    // top-level, `p`/`s` are JSON numbers, `i` is a large trade id that must
    // survive as u64 without precision loss.
    const REST_TRADES_BODY: &str = r#"{"trades":[{"t":"2024-06-01T13:00:00.123456789Z","x":"V","p":190.55,"s":100,"c":["@"],"i":52983525029461,"z":"C"},{"t":"2024-06-01T13:00:00.223456789Z","x":"V","p":190.56,"s":50,"i":52983525029462,"z":"C"}],"symbol":"AAPL","next_page_token":"MjAyNC..."}"#;

    #[test]
    fn parse_rest_trades_normalizes_both_elements() {
        let result = parse_rest_trades(
            REST_TRADES_BODY,
            &registry(),
            1_704_187_800_500_000_000,
            Source::AlpacaSip as i32,
        )
        .unwrap();
        assert_eq!(result.trades.len(), 2);
        assert_eq!(result.malformed, 0);

        assert_eq!(result.trades[0].instrument_id, "AAPL.US");
        assert_eq!(result.trades[0].source, Source::AlpacaSip as i32);
        assert_eq!(result.trades[0].price, "190.55");
        assert_eq!(result.trades[0].size, "100");
        assert_eq!(result.trades[0].seq, 52983525029461);
        assert_eq!(result.trades[0].ts_event_ns, 1_717_246_800_123_456_789);
        assert_eq!(result.trades[0].ts_recv_ns, 1_704_187_800_500_000_000);

        assert_eq!(result.trades[1].price, "190.56");
        assert_eq!(result.trades[1].size, "50");
        assert_eq!(result.trades[1].seq, 52983525029462);
    }

    #[test]
    fn parse_rest_trades_unknown_symbol_yields_empty_vec() {
        let body = r#"{"trades":[{"t":"2024-06-01T13:00:00Z","p":1.0,"s":1,"i":1}],"symbol":"NOTATRACKEDSYMBOL"}"#;
        let result = parse_rest_trades(body, &registry(), 0, Source::AlpacaSip as i32).unwrap();
        assert!(result.trades.is_empty());
        assert_eq!(result.malformed, 0);
    }

    #[test]
    fn parse_rest_trades_malformed_body_is_err() {
        assert!(parse_rest_trades("not json", &registry(), 0, Source::AlpacaSip as i32).is_err());
        assert!(parse_rest_trades(
            r#"{"symbol":"AAPL"}"#,
            &registry(),
            0,
            Source::AlpacaSip as i32
        )
        .is_err());
    }

    #[test]
    fn parse_rest_trades_preserves_high_precision_price_exactly() {
        // No f64 rounding: a price with more digits than f64 can round-trip
        // must come back byte-identical.
        let body = r#"{"trades":[{"t":"2024-06-01T13:00:00Z","p":190.123456789,"s":1,"i":1}],"symbol":"AAPL"}"#;
        let result = parse_rest_trades(body, &registry(), 0, Source::AlpacaSip as i32).unwrap();
        assert_eq!(result.trades.len(), 1);
        assert_eq!(result.trades[0].price, "190.123456789");
    }

    #[test]
    fn parse_rest_trades_counts_single_malformed_element() {
        // One trade has an unparseable price; the other is valid. The whole
        // page still succeeds, with the bad element dropped AND counted.
        let body = r#"{"trades":[{"t":"2024-06-01T13:00:00Z","p":"not-a-number","s":1,"i":1},{"t":"2024-06-01T13:00:01Z","p":190.5,"s":2,"i":2}],"symbol":"AAPL"}"#;
        let result = parse_rest_trades(body, &registry(), 0, Source::AlpacaSip as i32).unwrap();
        assert_eq!(result.trades.len(), 1);
        assert_eq!(result.trades[0].seq, 2);
        assert_eq!(result.malformed, 1);
    }
}
