//! Alpaca market-data v2 stream frames and their normalization to canonical
//! wire types. Only trades are handled in phase 1 (equities IEX feed → the
//! `Trade` type on `md.trades.v1`).
//!
//! Vendor frames are parsed leniently: Alpaca adds fields we don't need, and
//! serde ignores unknown keys by default. Strictness is reserved for the
//! strategy spec (CLAUDE.md). Conditions (`c`) and tape (`z`) are carried
//! through since `F-25`: they decide which bar fields a print may update
//! (`crate::eligibility`).

use std::borrow::Cow;
use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::value::RawValue;
use thiserror::Error;

use contracts::proto::market::{Trade, TradeCorrection};
use contracts::registry::{AssetClass, Registry};

use crate::decimal::{money_string, MoneyError};
use crate::time::{rfc3339_to_unix_ns, TimeError};

/// The venue key these frames resolve against in the instrument registry.
const VENUE: &str = "alpaca";

/// Which venue symbols a decode turns into instruments, and into which.
///
/// The registry's symbols resolve exactly as they always have. A stream may
/// also hold followed equities (DECISIONS 23): `SYM.US` stocks outside the
/// registry that core-api follows and feed-handlers subscribes at runtime.
/// Their prints resolve to that `SYM.US` id, the same rule
/// `Registry::resolve_broker` applies to the broker's order stream. Any other
/// symbol is still unknown and counted, never guessed at.
#[derive(Clone, Copy)]
pub struct Resolver<'a> {
    registry: &'a Registry,
    /// Alpaca symbols of the followed equities this stream subscribes.
    followed: Option<&'a BTreeSet<String>>,
}

impl<'a> Resolver<'a> {
    /// The registry's instruments only: what every caller resolved before
    /// followed equities existed (replay, the crypto feed, the golden tests).
    pub fn registry(registry: &'a Registry) -> Self {
        Self {
            registry,
            followed: None,
        }
    }

    /// The registry's instruments, plus `followed`: the Alpaca symbols of the
    /// followed equities the stream holds.
    pub fn with_followed(registry: &'a Registry, followed: &'a BTreeSet<String>) -> Self {
        Self {
            registry,
            followed: Some(followed),
        }
    }

    /// The instrument id `alpaca_symbol` stands for, if this resolver knows it.
    pub fn resolve(&self, alpaca_symbol: &str) -> Option<Cow<'a, str>> {
        if let Some(id) = self.registry.resolve(VENUE, alpaca_symbol) {
            return Some(Cow::Borrowed(id));
        }
        if !self.followed?.contains(alpaca_symbol) {
            return None;
        }
        let id = contracts::registry::synthetic_equity_id(alpaca_symbol)?;
        // `instrument` refuses an id whose symbol a registry instrument owns
        // (a crypto pair's slashless order-stream symbol): that is never a
        // stock, followed or not.
        let is_equity = self
            .registry
            .instrument(&id)
            .is_some_and(|i| i.asset_class == AssetClass::UsEquity);
        is_equity.then_some(Cow::Owned(id))
    }
}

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
    /// Exchange code. Absent on crypto frames.
    #[serde(rename = "x", default)]
    pub exchange: Option<String>,
    /// Sale conditions. Absent on crypto frames.
    #[serde(rename = "c", default)]
    pub conditions: Vec<String>,
    /// Tape (`A`, `B`: NYSE; `C`: Nasdaq). Absent on crypto frames.
    #[serde(rename = "z", default)]
    pub tape: Option<String>,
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
    normalize_rest_trade_with(
        trade,
        alpaca_symbol,
        Resolver::registry(registry),
        ts_recv_ns,
        source,
    )
}

/// [`normalize_rest_trade`] through `resolver`, so a followed equity's
/// backfilled prints resolve as its live ones do.
pub fn normalize_rest_trade_with(
    trade: &alpaca_rs_client::data::models::Trade,
    alpaca_symbol: &str,
    resolver: Resolver<'_>,
    ts_recv_ns: i64,
    source: i32,
) -> Option<Trade> {
    let instrument_id = resolver.resolve(alpaca_symbol)?;
    Some(Trade {
        instrument_id: instrument_id.to_string(),
        source,
        ts_event_ns: trade.timestamp.timestamp_nanos_opt()?,
        ts_recv_ns,
        price: trade.price.to_string(),
        size: trade.size.to_string(),
        seq: trade_seq(trade.id.as_ref()),
        exchange: trade.exchange.clone().unwrap_or_default(),
        conditions: trade.conditions.clone(),
        tape: trade.tape.clone().unwrap_or_default(),
    })
}

/// Result of decoding one raw stream/capture batch: the normalized trades plus
/// counts of the two ways an element can be skipped instead of produced.
#[derive(Debug, Default, PartialEq)]
pub struct BatchDecode {
    pub trades: Vec<Trade>,
    /// Elements tagged `T=="c"` (correction) or `T=="x"` (cancel/error): the
    /// vendor amending a trade it already sent (#113).
    pub corrections: Vec<TradeCorrection>,
    /// Trade, correction or cancel elements whose venue symbol wasn't in the
    /// registry.
    pub unknown: u64,
    /// Trade, correction or cancel elements that failed to parse or
    /// normalize, plus 1 if the whole batch wasn't a parseable JSON array.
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
    decode_trade_batch_with(text, Resolver::registry(registry), ts_recv_ns, source)
}

/// [`decode_trade_batch`] through `resolver`: the live equities stream passes
/// the followed equities it subscribes, so their prints resolve to their
/// `SYM.US` ids. With [`Resolver::registry`] it is exactly
/// `decode_trade_batch`.
pub fn decode_trade_batch_with(
    text: &str,
    resolver: Resolver<'_>,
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
        if t == "c" || t == "x" {
            match normalize_amendment(t, raw.get(), resolver, ts_recv_ns, source) {
                Ok(Some(correction)) => result.corrections.push(correction),
                Ok(None) => result.unknown += 1,
                Err(()) => result.malformed += 1,
            }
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
        match normalize_trade_with(&frame, resolver, ts_recv_ns, source) {
            Ok(Some(trade)) => result.trades.push(trade),
            Ok(None) => result.unknown += 1,
            Err(_) => result.malformed += 1,
        }
    }
    result
}

/// A trade correction (`"T":"c"`). The shape is Alpaca's documented one
/// (`oi op os` / `ci cp cs`), which is also what alpacahq's own Go client
/// decodes. Money stays raw JSON until it is validated into a decimal.
#[derive(Deserialize)]
struct AlpacaCorrection<'a> {
    #[serde(rename = "S")]
    symbol: String,
    #[serde(rename = "t")]
    timestamp: String,
    #[serde(rename = "x")]
    exchange: String,
    #[serde(rename = "oi")]
    orig_id: u64,
    #[serde(rename = "op", borrow)]
    orig_price: &'a RawValue,
    #[serde(rename = "os", borrow)]
    orig_size: &'a RawValue,
    #[serde(rename = "ci")]
    corrected_id: u64,
    #[serde(rename = "cp", borrow)]
    corrected_price: &'a RawValue,
    #[serde(rename = "cs", borrow)]
    corrected_size: &'a RawValue,
}

/// A trade cancel or error (`"T":"x"`): the trade fields plus an action.
/// Parsed twice rather than with `#[serde(flatten)]`, which buffers the
/// element and cannot hand a `RawValue` through.
#[derive(Deserialize)]
struct CancelAction<'a> {
    #[serde(rename = "a")]
    action: &'a str,
}

/// Normalize a `c` or `x` element. `Ok(None)` is an untracked symbol; `Err`
/// is a frame that did not parse, or an action this code cannot classify —
/// guessing would remove (or keep) a print the vendor did not say to.
fn normalize_amendment(
    tag: &str,
    raw: &str,
    resolver: Resolver<'_>,
    ts_recv_ns: i64,
    source: i32,
) -> Result<Option<TradeCorrection>, ()> {
    use contracts::proto::market::TradeCorrectionKind as Kind;
    if tag == "c" {
        let c: AlpacaCorrection = serde_json::from_str(raw).map_err(drop)?;
        let Some(instrument_id) = resolver.resolve(&c.symbol) else {
            return Ok(None);
        };
        return Ok(Some(TradeCorrection {
            instrument_id: instrument_id.to_string(),
            source,
            ts_event_ns: rfc3339_to_unix_ns(&c.timestamp).map_err(drop)?,
            ts_recv_ns,
            kind: Kind::Corrected as i32,
            orig_seq: c.orig_id,
            orig_price: money_string(c.orig_price).map_err(drop)?,
            orig_size: money_string(c.orig_size).map_err(drop)?,
            corrected_seq: c.corrected_id,
            corrected_price: money_string(c.corrected_price).map_err(drop)?,
            corrected_size: money_string(c.corrected_size).map_err(drop)?,
            exchange: c.exchange,
            seq: c.corrected_id,
        }));
    }
    let CancelAction { action } = serde_json::from_str(raw).map_err(drop)?;
    let frame: AlpacaTrade = serde_json::from_str(raw).map_err(drop)?;
    // The docs send "C"/"E"; alpaca-rs-client models "canceled"/"errored".
    // Both spellings are accepted, nothing else is.
    let kind = match action {
        "C" | "canceled" => Kind::Canceled,
        "E" | "errored" => Kind::Errored,
        _ => return Err(()),
    };
    // Without its exchange a trade id names no print (see TradeCorrection).
    if frame.exchange.as_deref().unwrap_or_default().is_empty() {
        return Err(());
    }
    let Some(trade) = normalize_trade_with(&frame, resolver, ts_recv_ns, source).map_err(drop)?
    else {
        return Ok(None);
    };
    Ok(Some(TradeCorrection {
        instrument_id: trade.instrument_id,
        source,
        ts_event_ns: trade.ts_event_ns,
        ts_recv_ns,
        kind: kind as i32,
        orig_seq: trade.seq,
        orig_price: trade.price,
        orig_size: trade.size,
        exchange: trade.exchange,
        seq: trade.seq,
        ..Default::default()
    }))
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
    normalize_trade_with(frame, Resolver::registry(registry), ts_recv_ns, source)
}

/// [`normalize_trade`] through `resolver`.
pub fn normalize_trade_with(
    frame: &AlpacaTrade,
    resolver: Resolver<'_>,
    ts_recv_ns: i64,
    source: i32,
) -> Result<Option<Trade>, NormalizeError> {
    let Some(instrument_id) = resolver.resolve(&frame.symbol) else {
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
        exchange: frame.exchange.clone().unwrap_or_default(),
        conditions: frame.conditions.clone(),
        tape: frame.tape.clone().unwrap_or_default(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::proto::market::{Source, TradeCorrectionKind};

    fn registry() -> Registry {
        Registry::load_default().unwrap()
    }

    fn parse(json: &str) -> AlpacaTrade<'_> {
        serde_json::from_str(json).unwrap()
    }

    // A real-shape Alpaca v2 trade frame: price is a JSON number, size a number,
    // with exchange, conditions and tape.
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
        assert_eq!(trade.exchange, "V");
        // F-25: conditions and tape are carried verbatim.
        assert_eq!(trade.conditions, vec!["@".to_string(), "I".to_string()]);
        assert_eq!(trade.tape, "C");
    }

    /// A trade id is "sent by the exchange" (Alpaca), so a cancel that does not
    /// say which exchange cannot name a print and must not be acted on.
    #[test]
    fn a_cancel_without_an_exchange_is_malformed() {
        let bare = DOC_CANCEL.replace(r#""x":"D","#, "");
        let decoded = decode_trade_batch(&format!("[{bare}]"), &registry(), 0, 1);
        assert!(decoded.corrections.is_empty());
        assert_eq!(decoded.malformed, 1);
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

    fn followed(symbols: &[&str]) -> BTreeSet<String> {
        symbols.iter().map(|s| s.to_string()).collect()
    }

    /// DECISIONS 23: a followed equity's print resolves to its `SYM.US` id;
    /// the same print for a symbol the stream does not follow is unknown, as
    /// before; and the registry's own symbols resolve exactly as they did.
    #[test]
    fn a_followed_symbol_resolves_to_its_synthetic_id_and_nothing_else_moves() {
        let r = registry();
        let set = followed(&["TSLA", "BRK.B"]);
        let with = Resolver::with_followed(&r, &set);
        assert_eq!(with.resolve("TSLA").as_deref(), Some("TSLA.US"));
        assert_eq!(with.resolve("BRK.B").as_deref(), Some("BRK.B.US"));
        assert_eq!(with.resolve("NVDA"), None, "not followed");
        assert_eq!(with.resolve("AAPL").as_deref(), Some("AAPL.US"), "registry");
        assert_eq!(with.resolve("BTC/USD").as_deref(), Some("BTC-USD.X"));
        let plain = Resolver::registry(&r);
        assert_eq!(plain.resolve("TSLA"), None, "no followed set, no stock");
    }

    /// A crypto pair's slashless order-stream symbol, or a symbol outside the
    /// order path's grammar, never becomes a stock, even if it reached the
    /// followed set.
    #[test]
    fn a_followed_entry_that_is_not_a_stock_symbol_resolves_to_nothing() {
        let r = registry();
        let set = followed(&["BTCUSD", "nvda", "TOOLONGSYMBOL"]);
        let with = Resolver::with_followed(&r, &set);
        for s in ["nvda", "TOOLONGSYMBOL"] {
            assert_eq!(with.resolve(s), None, "{s}");
        }
        // The registry already owns BTCUSD (BTC-USD.X's order-stream symbol)
        // and still answers for it; it never becomes the stock BTCUSD.US.
        assert_eq!(
            with.resolve("BTCUSD"),
            Resolver::registry(&r).resolve("BTCUSD")
        );
        assert_ne!(with.resolve("BTCUSD").as_deref(), Some("BTCUSD.US"));
    }

    /// The batch decoder through a resolver: a followed symbol's trade is
    /// produced under its `SYM.US` id, an unfollowed one is still counted
    /// unknown.
    #[test]
    fn a_batch_through_a_followed_resolver_produces_the_followed_print() {
        let r = registry();
        let set = followed(&["TSLA"]);
        let batch = r#"[{"T":"t","S":"TSLA","i":1,"p":250.0,"s":5,"t":"2024-01-02T09:30:00Z"},{"T":"t","S":"NVDA","i":2,"p":500.0,"s":1,"t":"2024-01-02T09:30:00Z"}]"#;
        let decoded = decode_trade_batch_with(
            batch,
            Resolver::with_followed(&r, &set),
            1,
            Source::AlpacaSip as i32,
        );
        assert_eq!(decoded.trades.len(), 1);
        assert_eq!(decoded.trades[0].instrument_id, "TSLA.US");
        assert_eq!(decoded.trades[0].price, "250.0");
        assert_eq!(decoded.unknown, 1, "NVDA is not followed");
        // Without the set, exactly today's answer: both unknown.
        let plain = decode_trade_batch(batch, &r, 1, Source::AlpacaSip as i32);
        assert!(plain.trades.is_empty());
        assert_eq!(plain.unknown, 2);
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

    // DOC-DERIVED, NOT GOLDEN FIXTURES. No correction or cancel frame has been
    // captured off the wire yet; these are the examples from Alpaca's
    // "Real-time Stock Data" page (docs.alpaca.markets/docs/real-time-stock-pricing-data,
    // fetched 2026-09-16), with the symbol swapped to one the registry tracks.
    // The field set matches alpacahq/alpaca-trade-api-go
    // marketdata/stream/message.go (`oi op os oc ci cp cs cc` / `i p s a`).
    const DOC_CORRECTION: &str = r#"{"T":"c","S":"AAPL","x":"M","oi":52983525033527,"op":39.1582,"os":440000,"oc":[" ","7"],"ci":52983525034326,"cp":39.1809,"cs":440000,"cc":[" ","7"],"z":"B","t":"2023-04-06T14:25:06.542305024Z"}"#;
    const DOC_CANCEL: &str = r#"{"T":"x","S":"AAPL","i":465,"x":"D","p":105.31,"s":300,"a":"C","z":"C","t":"2023-04-06T13:15:42.83540958Z"}"#;

    #[test]
    fn a_correction_names_the_original_print_and_carries_its_replacement() {
        let batch = format!("[{AAPL_TRADE},{DOC_CORRECTION}]");
        let decoded = decode_trade_batch(&batch, &registry(), 7, Source::AlpacaSip as i32);
        assert_eq!(decoded.trades.len(), 1, "the trade beside it is untouched");
        assert_eq!(decoded.malformed, 0);
        let [c] = decoded.corrections.as_slice() else {
            panic!("expected one correction, got {:?}", decoded.corrections)
        };
        assert_eq!(c.instrument_id, "AAPL.US");
        assert_eq!(c.source, Source::AlpacaSip as i32);
        assert_eq!(c.kind, TradeCorrectionKind::Corrected as i32);
        assert_eq!(c.ts_event_ns, 1_680_791_106_542_305_024);
        assert_eq!(c.ts_recv_ns, 7);
        assert_eq!(c.orig_seq, 52983525033527);
        assert_eq!(c.orig_price, "39.1582");
        assert_eq!(c.orig_size, "440000");
        assert_eq!(c.corrected_seq, 52983525034326);
        assert_eq!(c.corrected_price, "39.1809");
        assert_eq!(c.corrected_size, "440000");
        assert_eq!(c.exchange, "M");
        assert_eq!(c.seq, 52983525034326, "seq is the replacement print's id");
    }

    #[test]
    fn a_cancel_and_an_error_both_bust_the_original_print() {
        let error = DOC_CANCEL.replace(r#""a":"C""#, r#""a":"E""#);
        let batch = format!("[{DOC_CANCEL},{error}]");
        let decoded = decode_trade_batch(&batch, &registry(), 0, Source::AlpacaSip as i32);
        let kinds: Vec<i32> = decoded.corrections.iter().map(|c| c.kind).collect();
        assert_eq!(
            kinds,
            [
                TradeCorrectionKind::Canceled as i32,
                TradeCorrectionKind::Errored as i32
            ]
        );
        let c = &decoded.corrections[0];
        assert_eq!(c.orig_seq, 465);
        assert_eq!(c.orig_price, "105.31");
        assert_eq!(c.orig_size, "300");
        assert_eq!(c.corrected_seq, 0);
        assert_eq!(c.exchange, "D");
        assert_eq!(c.seq, 465, "seq is the busted print's id");
        assert!(c.corrected_price.is_empty());
    }

    /// An action we cannot classify must not be guessed at: removing a print
    /// the vendor did not bust corrupts the bar as surely as keeping one it
    /// did. It is counted malformed so the metric shows it.
    #[test]
    fn an_unrecognised_cancel_action_is_malformed_not_guessed() {
        let odd = DOC_CANCEL.replace(r#""a":"C""#, r#""a":"Z""#);
        let decoded = decode_trade_batch(&format!("[{odd}]"), &registry(), 0, 1);
        assert!(decoded.corrections.is_empty());
        assert_eq!(decoded.malformed, 1);
    }

    #[test]
    fn a_correction_for_an_untracked_symbol_is_counted_unknown() {
        let other = DOC_CORRECTION.replace(r#""S":"AAPL""#, r#""S":"EEM""#);
        let decoded = decode_trade_batch(&format!("[{other}]"), &registry(), 0, 1);
        assert!(decoded.corrections.is_empty());
        assert_eq!(decoded.unknown, 1);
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
