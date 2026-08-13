//! Decoding Alpaca's historical crypto bar payload into rows for
//! `md_bars_1m`. Pure and separately testable — the HTTP paging lives in
//! `main.rs`, so everything that can be wrong about a *bar* can be tested
//! without a network.
//!
//! # Money never round-trips through a float
//!
//! Alpaca sends bar OHLCV as JSON *numbers*, not the quoted strings its order
//! endpoints use — so `serde` would happily hand back `f64` and CLAUDE.md's
//! "money is never a float" would be violated at the boundary, silently and
//! before any of our own code ran.
//!
//! So the numeric fields are held as [`serde_json::value::RawValue`] — the
//! literal bytes from the document — and that text is parsed into `Decimal`.
//!
//! `serde_json::Number` is NOT good enough here, which is worth recording
//! because it looks like it is. Without the `arbitrary_precision` feature (the
//! workspace enables `raw_value`, not that), `Number` stores an `f64`, so the
//! rounding has already happened before you can call `to_string` on it. The
//! first version of this module did exactly that and read as a clean textual
//! conversion while being a float conversion underneath.
//!
//! Note also what does NOT demonstrate any of this. Real crypto prices are
//! short enough that an `f64` round trip is invisible — Rust prints the
//! shortest text that round-trips, so `64866.3605` survives `as_f64()`
//! unchanged, and asserting on captured prices leaves a float bug completely
//! undetected (verified by mutation, not assumed). Only a value carrying more
//! significant digits than an `f64` holds separates the two implementations,
//! which is what `a_price_beyond_f64_precision_survives_intact` exists for —
//! and it is the test that caught the `Number` version.

use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::value::RawValue;
use std::str::FromStr;

/// A decoded bar, in the shape `md_bars_1m` stores.
#[derive(Debug, Clone, PartialEq)]
pub struct BarRow {
    pub ts_open_ns: i64,
    pub open: Decimal,
    pub high: Decimal,
    pub low: Decimal,
    pub close: Decimal,
    pub volume: Decimal,
    pub trade_count: i64,
}

#[derive(Debug, thiserror::Error)]
pub enum BarDecodeError {
    #[error("parsing bar payload: {0}")]
    Json(#[from] serde_json::Error),
    #[error("bar timestamp {0:?} is not RFC3339")]
    Timestamp(String),
    #[error("bar field {field} value {value:?} is not a decimal")]
    Decimal { field: &'static str, value: String },
}

#[derive(Deserialize)]
struct RawPage {
    /// Keyed by the VENUE symbol (`BTC/USD`), not our instrument id.
    #[serde(default)]
    bars: std::collections::HashMap<String, Vec<RawBar>>,
    #[serde(default)]
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
struct RawBar {
    t: String,
    o: Box<RawValue>,
    h: Box<RawValue>,
    l: Box<RawValue>,
    c: Box<RawValue>,
    #[serde(default)]
    v: Option<Box<RawValue>>,
    #[serde(default)]
    n: Option<i64>,
}

/// One decoded page: the bars for the requested venue symbol, plus the token
/// that fetches the next page (`None` = this was the last one).
#[derive(Debug, Clone, PartialEq)]
pub struct Page {
    pub bars: Vec<BarRow>,
    pub next_page_token: Option<String>,
}

/// Parse a numeric field straight from its JSON source text.
///
/// `RawValue` rather than `serde_json::Number` on purpose. Without the
/// `arbitrary_precision` feature, `Number` stores an `f64`, so the rounding
/// has already happened by the time you can call `to_string` on it — the
/// conversion looks textual and is not. `RawValue` hands back the literal
/// bytes from the document, which is the only representation that has not yet
/// been through a float.
fn to_decimal(field: &'static str, raw: &RawValue) -> Result<Decimal, BarDecodeError> {
    let text = raw.get().trim();
    Decimal::from_str(text).map_err(|_| BarDecodeError::Decimal {
        field,
        value: text.to_string(),
    })
}

/// Decode one response page, taking only the bars for `venue_symbol`.
///
/// A page that carries no entry for `venue_symbol` decodes to an EMPTY bar
/// list rather than an error: Alpaca omits the key entirely for a window with
/// no data, which is a legitimate answer for a quiet period, not a failure.
/// The caller distinguishes "no data" from "no more pages" using
/// `next_page_token`.
pub fn decode_page(body: &str, venue_symbol: &str) -> Result<Page, BarDecodeError> {
    let raw: RawPage = serde_json::from_str(body)?;
    let mut bars = Vec::new();
    for rb in raw.bars.get(venue_symbol).into_iter().flatten() {
        let ts = chrono::DateTime::parse_from_rfc3339(&rb.t)
            .map_err(|_| BarDecodeError::Timestamp(rb.t.clone()))?;
        let ts_open_ns = ts
            .timestamp_nanos_opt()
            .ok_or_else(|| BarDecodeError::Timestamp(rb.t.clone()))?;
        bars.push(BarRow {
            ts_open_ns,
            open: to_decimal("o", &rb.o)?,
            high: to_decimal("h", &rb.h)?,
            low: to_decimal("l", &rb.l)?,
            close: to_decimal("c", &rb.c)?,
            volume: match &rb.v {
                Some(v) => to_decimal("v", v)?,
                None => Decimal::ZERO,
            },
            trade_count: rb.n.unwrap_or(0),
        });
    }
    Ok(Page {
        bars,
        next_page_token: raw.next_page_token,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A REAL captured response from
    /// `data.alpaca.markets/v1beta3/crypto/us/bars?symbols=BTC/USD&timeframe=1Min`
    /// on 2026-08-13, saved verbatim. CLAUDE.md: golden fixtures are captured
    /// wire frames, never hand-written — the legacy system's fabricated
    /// fixtures stayed green while real frames failed.
    const REAL_PAGE: &str = include_str!("../tests/fixtures/alpaca_crypto_bars_1m.json");

    #[test]
    fn decodes_the_captured_page_exactly() {
        let page = decode_page(REAL_PAGE, "BTC/USD").unwrap();
        assert_eq!(page.bars.len(), 3);

        assert_eq!(page.bars[2].open, Decimal::from_str("64866.3605").unwrap());
        assert_eq!(page.bars[0].open, Decimal::from_str("64880.5").unwrap());
        assert_eq!(page.bars[0].high, Decimal::from_str("64880.5").unwrap());
        assert_eq!(page.bars[0].low, Decimal::from_str("64863.2").unwrap());
        assert_eq!(page.bars[0].close, Decimal::from_str("64872.88").unwrap());

        // 2026-07-14T23:30:00Z, and the bars stay in wire order.
        assert_eq!(page.bars[0].ts_open_ns, 1_784_071_800_000_000_000);
        assert_eq!(page.bars[1].ts_open_ns, 1_784_071_860_000_000_000);
        assert_eq!(page.bars[2].ts_open_ns, 1_784_071_920_000_000_000);

        assert_eq!(
            page.next_page_token.as_deref(),
            Some("QlRDL1VTRHxNfDE3ODQwNzE5ODAwMDAwMDAwMDA=")
        );
    }

    /// The one that actually proves the decimal path.
    ///
    /// Real Alpaca prices do NOT catch a float bug, and it is worth being
    /// precise about why: Rust prints an `f64` using the shortest text that
    /// round-trips, so `64866.3605` parsed as `f64` and printed again is still
    /// `"64866.3605"`. Routing the captured fixture through `as_f64()` leaves
    /// every assertion in the test above passing — that was verified by
    /// mutation, not assumed. Those assertions pin the decoding; they say
    /// nothing about floats.
    ///
    /// Catching it needs a value with more significant digits than an `f64`
    /// carries (~17). This payload is synthetic for exactly that reason: it is
    /// a unit test of the decoder's precision, not a claim about what the
    /// vendor sends.
    ///
    /// This test earned its place immediately — it failed against the original
    /// `serde_json::Number` implementation, which had already rounded the
    /// value to an `f64` during deserialization, and is why the decoder reads
    /// `RawValue` instead.
    #[test]
    fn a_price_beyond_f64_precision_survives_intact() {
        let body = r#"{"bars":{"BTC/USD":[{"t":"2026-07-14T23:30:00Z",
            "o":0.1234567890123456789,"h":1,"l":1,"c":1,"v":0,"n":0}]}}"#;
        let page = decode_page(body, "BTC/USD").unwrap();
        assert_eq!(
            page.bars[0].open,
            Decimal::from_str("0.1234567890123456789").unwrap(),
            "a float round trip would have rounded this to 17 significant digits"
        );
    }

    /// Alpaca really does send `"v":0` on these bars (it is in the fixture).
    /// Zero volume must decode as zero, not as "missing" — a bar dropped here
    /// is a hole in a backtest's price series.
    #[test]
    fn zero_volume_is_a_value_not_an_absence() {
        let page = decode_page(REAL_PAGE, "BTC/USD").unwrap();
        assert_eq!(page.bars[0].volume, Decimal::ZERO);
        assert_eq!(page.bars[0].trade_count, 0);
    }

    /// The response is keyed by venue symbol. Asking for an instrument the
    /// page does not carry must yield no bars — NOT the other symbol's bars,
    /// which would file one instrument's prices under another's id.
    #[test]
    fn a_symbol_absent_from_the_page_yields_no_bars() {
        let page = decode_page(REAL_PAGE, "ETH/USD").unwrap();
        assert!(page.bars.is_empty());
        // Still reports the token: "no bars for this symbol" and "no more
        // pages" are different facts and the caller acts on them differently.
        assert!(page.next_page_token.is_some());
    }

    #[test]
    fn a_final_page_has_no_token() {
        let body = r#"{"bars":{"BTC/USD":[]},"next_page_token":null}"#;
        let page = decode_page(body, "BTC/USD").unwrap();
        assert!(page.bars.is_empty());
        assert_eq!(page.next_page_token, None);
    }

    #[test]
    fn a_malformed_timestamp_is_an_error_not_a_silent_zero() {
        let body = r#"{"bars":{"BTC/USD":[{"t":"yesterday","o":1,"h":1,"l":1,"c":1}]}}"#;
        let err = decode_page(body, "BTC/USD").unwrap_err();
        assert!(matches!(err, BarDecodeError::Timestamp(_)), "got {err:?}");
    }
}
