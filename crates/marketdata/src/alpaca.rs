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

use contracts::proto::market::{Source, Trade};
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

/// Normalize an Alpaca equities trade into the canonical [`Trade`] wire type,
/// resolving the venue symbol through the registry and stamping our receive
/// clock. `ts_recv_ns` is the caller's read of the local clock when the frame
/// arrived.
///
/// Returns `Ok(None)` when the venue symbol isn't in the registry: an unknown
/// symbol is a skip the caller counts and logs, not a hard error that should
/// tear down the stream.
pub fn normalize_trade(
    frame: &AlpacaTrade,
    registry: &Registry,
    ts_recv_ns: i64,
) -> Result<Option<Trade>, NormalizeError> {
    let Some(instrument_id) = registry.resolve(VENUE, &frame.symbol) else {
        return Ok(None);
    };
    Ok(Some(Trade {
        instrument_id: instrument_id.to_string(),
        source: Source::AlpacaSip as i32,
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
        let trade = normalize_trade(&frame, &registry(), 1_704_187_800_500_000_000)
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
        assert!(normalize_trade(&frame, &registry(), 0).unwrap().is_none());
    }

    #[test]
    fn quoted_string_price_is_accepted() {
        // Defensive: some Alpaca endpoints quote numerics; the normalizer must
        // handle a string price without float drift.
        let frame =
            parse(r#"{"T":"t","S":"SPY","i":7,"p":"475.30","s":"100","t":"2024-01-02T09:30:00Z"}"#);
        let trade = normalize_trade(&frame, &registry(), 0).unwrap().unwrap();
        assert_eq!(trade.instrument_id, "SPY.US");
        assert_eq!(trade.price, "475.30");
        assert_eq!(trade.size, "100");
    }
}
