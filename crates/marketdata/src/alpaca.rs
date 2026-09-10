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
/// The trade id as a `seq`, which is what gap detection counts on.
///
/// Alpaca types this loosely: equities send a number, crypto sends a string.
/// A value that is not a non-negative integer reads as `0` — the same "no
/// usable sequence" the stream decoder produces for a frame without one, so a
/// gap check sees an absence rather than a fabricated ordering.
fn trade_seq(id: Option<&alpaca_rs_client::data::models::TradeId>) -> u64 {
    use alpaca_rs_client::data::models::TradeId;
    match id {
        Some(TradeId::Int(n)) => u64::try_from(*n).unwrap_or(0),
        Some(TradeId::Str(s)) => s.parse().unwrap_or(0),
        None => 0,
    }
}

/// Normalize ONE trade from Alpaca's REST history into the canonical `Trade`.
///
/// The REST half used to parse the response body here, with `RawValue` fields
/// so prices never touched an f64. `alpaca-rs-client` 0.3.0 made the REST data
/// models `Decimal`, so the parse is the SDK's and this is only a mapping:
/// `Decimal::to_string` is a formatting step, not a re-parse.
///
/// The STREAM half below is unchanged and still parses raw text, because the
/// SDK's stream models remain `f64` — see `decode_trade_batch`.
///
/// `None` when the symbol is not in the registry, which is a skip rather than
/// an error: an instrument we do not track is not a malformed frame.
pub fn normalize_rest_trade(
    trade: &alpaca_rs_client::data::models::Trade,
    alpaca_symbol: &str,
    registry: &Registry,
    ts_recv_ns: i64,
    source: i32,
) -> Option<Trade> {
    let instrument_id = registry.resolve(VENUE, alpaca_symbol)?;
    Some(Trade {
        instrument_id: instrument_id.to_string(),
        source,
        ts_event_ns: trade.timestamp.timestamp_nanos_opt()?,
        ts_recv_ns,
        price: trade.price.to_string(),
        size: trade.size.to_string(),
        seq: trade_seq(trade.id.as_ref()),
    })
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

    /// Representative `GET /v2/stocks/{symbol}/trades` element: `p`/`s` are
    /// JSON NUMBERS (not quoted strings, unlike the order endpoints) and `i` is
    /// a large trade id that must survive as u64 without precision loss.
    ///
    /// Parsed through the SDK, which is the point: the exactness now belongs to
    /// `alpaca_rs_client::de`, and this asserts the platform still gets the
    /// values it depends on out the other side.
    fn rest_trade(json: &str) -> alpaca_rs_client::data::models::Trade {
        serde_json::from_str(json).expect("rest trade parses")
    }

    #[test]
    fn a_rest_trade_normalizes_with_exact_decimals_and_its_id_as_seq() {
        let t = rest_trade(
            r#"{"t":"2024-06-01T13:00:00.123456789Z","x":"V","p":190.55,"s":100,"c":["@"],"i":52983525029461,"z":"C"}"#,
        );
        let out = normalize_rest_trade(
            &t,
            "AAPL",
            &registry(),
            1_704_187_800_500_000_000,
            Source::AlpacaSip as i32,
        )
        .expect("tracked symbol normalizes");

        assert_eq!(out.instrument_id, "AAPL.US");
        assert_eq!(out.source, Source::AlpacaSip as i32);
        assert_eq!(out.price, "190.55");
        assert_eq!(out.size, "100");
        assert_eq!(out.seq, 52983525029461);
        assert_eq!(out.ts_event_ns, 1_717_246_800_123_456_789);
        assert_eq!(out.ts_recv_ns, 1_704_187_800_500_000_000);
    }

    /// An instrument we do not track is a SKIP, not an error: the backfill
    /// counts errors, and a symbol outside the registry is not a malformed
    /// frame.
    #[test]
    fn an_untracked_symbol_is_skipped_rather_than_failed() {
        let t = rest_trade(r#"{"t":"2024-06-01T13:00:00Z","p":1.0,"s":1,"i":1}"#);
        assert!(normalize_rest_trade(
            &t,
            "NOTATRACKEDSYMBOL",
            &registry(),
            0,
            Source::AlpacaSip as i32
        )
        .is_none());
    }

    /// Alpaca types the trade id loosely — a number for equities, a STRING for
    /// crypto — and `seq` drives gap detection. A value that is not a
    /// non-negative integer must read as 0 (an absence) rather than a
    /// fabricated ordering.
    #[test]
    fn a_string_trade_id_parses_and_an_unusable_one_reads_as_absent() {
        let numeric_string = rest_trade(r#"{"t":"2024-06-01T13:00:00Z","p":1.0,"s":1,"i":"42"}"#);
        let out = normalize_rest_trade(&numeric_string, "AAPL", &registry(), 0, 0).unwrap();
        assert_eq!(out.seq, 42);

        let opaque = rest_trade(r#"{"t":"2024-06-01T13:00:00Z","p":1.0,"s":1,"i":"abc-123"}"#);
        let out = normalize_rest_trade(&opaque, "AAPL", &registry(), 0, 0).unwrap();
        assert_eq!(out.seq, 0, "an unusable id must not fabricate an ordering");

        let negative = rest_trade(r#"{"t":"2024-06-01T13:00:00Z","p":1.0,"s":1,"i":-5}"#);
        let out = normalize_rest_trade(&negative, "AAPL", &registry(), 0, 0).unwrap();
        assert_eq!(out.seq, 0);
    }

    /// No f64 rounding at this boundary. The exactness itself lives in
    /// `alpaca_rs_client::de` now, but the platform's guarantee is that a price
    /// arrives here byte-identical, so it is asserted here too.
    #[test]
    fn a_high_precision_price_survives_the_sdk_intact() {
        let t = rest_trade(r#"{"t":"2024-06-01T13:00:00Z","p":190.123456789,"s":1,"i":1}"#);
        let out = normalize_rest_trade(&t, "AAPL", &registry(), 0, Source::AlpacaSip as i32)
            .expect("normalizes");
        assert_eq!(out.price, "190.123456789");
    }

    /// BEHAVIOUR CHANGE, pinned deliberately.
    ///
    /// `parse_rest_trades` used to drop a single unparseable element, count it,
    /// and return the rest of the page. The SDK deserializes the page as a
    /// whole, so an unusable price now fails the WHOLE page and the backfill
    /// aborts the remaining pages for that symbol.
    ///
    /// Accepted, because the old behaviour was the worse of the two: silently
    /// dropping one trade leaves a hole in a sequence that gap detection then
    /// reports as missing data, with nothing pointing at the real cause. A page
    /// that refuses outright is loud, and the window is retried rather than
    /// half-ingested.
    #[test]
    fn an_unparseable_price_fails_the_page_rather_than_dropping_one_trade() {
        let page = r#"[{"t":"2024-06-01T13:00:00Z","p":"not-a-number","s":1,"i":1},
                       {"t":"2024-06-01T13:00:01Z","p":190.5,"s":2,"i":2}]"#;
        let parsed: Result<Vec<alpaca_rs_client::data::models::Trade>, _> =
            serde_json::from_str(page);
        assert!(
            parsed.is_err(),
            "an unusable price must refuse the page, not vanish from it"
        );
    }
}
