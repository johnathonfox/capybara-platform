//! Pure, WASM-safe gateway WS protocol: parse the ServerMsg wire, fold quotes
//! into MarketState, build the subscribe frame, compute reconnect backoff.
//! No web-sys / no I/O here — that lives in socket.rs and stays untested-by-unit.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct QuoteUpdate {
    pub instrument_id: String,
    #[serde(default)]
    pub bid_px: String,
    #[serde(default)]
    pub bid_sz: String,
    #[serde(default)]
    pub ask_px: String,
    #[serde(default)]
    pub ask_sz: String,
    #[serde(default)]
    pub mid: String,
    pub ts_ns: i64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type")]
pub enum ServerMsg {
    #[serde(rename = "snapshot")]
    Snapshot {
        #[serde(default)]
        quotes: Vec<QuoteUpdate>,
    },
    #[serde(rename = "quote.update")]
    Quote(QuoteUpdate),
    #[serde(rename = "order.update")]
    Order(serde_json::Value), // SP3
    #[serde(rename = "position.update")]
    Position(serde_json::Value), // SP3
    #[serde(rename = "pong")]
    Pong,
    #[serde(rename = "error")]
    Error {
        #[serde(default)]
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct MarketState {
    pub quotes: BTreeMap<String, QuoteUpdate>, // by instrument_id
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Connecting,
    Open,
    Reconnecting,
}

/// Effective mid for a quote: `mid` if non-empty and parseable, else the
/// bid/ask midpoint. Returns None if neither is available.
pub fn effective_mid(q: &QuoteUpdate) -> Option<rust_decimal::Decimal> {
    use std::str::FromStr;
    let m = q.mid.trim();
    if !m.is_empty() {
        if let Ok(d) = rust_decimal::Decimal::from_str(m) {
            return Some(d);
        }
    }
    let bid = rust_decimal::Decimal::from_str(q.bid_px.trim()).ok()?;
    let ask = rust_decimal::Decimal::from_str(q.ask_px.trim()).ok()?;
    Some((bid + ask) / rust_decimal::Decimal::from(2))
}

/// Fold one message into state (quotes only; SP3 handles orders/positions).
pub fn fold(mut state: MarketState, msg: ServerMsg) -> MarketState {
    match msg {
        ServerMsg::Quote(q) => {
            state.quotes.insert(q.instrument_id.clone(), q);
        }
        ServerMsg::Snapshot { quotes } => {
            for q in quotes {
                state.quotes.insert(q.instrument_id.clone(), q);
            }
        }
        _ => {}
    }
    state
}

pub fn subscribe_json(instruments: &[String]) -> String {
    serde_json::json!({ "type": "subscribe", "instruments": instruments }).to_string()
}

/// Reconnect backoff: 250ms doubling, capped at 5s. attempt starts at 0.
pub fn backoff_delay_ms(attempt: u32) -> u64 {
    let shifted = 250u64.saturating_mul(1u64 << attempt.min(5));
    shifted.min(5000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quote_update() {
        let m: ServerMsg = serde_json::from_str(
            r#"{"type":"quote.update","instrument_id":"AAPL.US","bid_px":"100.25","bid_sz":"1","ask_px":"100.27","ask_sz":"1","mid":"","ts_ns":1}"#
        ).unwrap();
        assert!(matches!(m, ServerMsg::Quote(ref q) if q.instrument_id == "AAPL.US"));
    }

    #[test]
    fn fold_updates_the_right_instrument() {
        let s = fold(
            MarketState::default(),
            ServerMsg::Quote(QuoteUpdate {
                instrument_id: "BTC-USD.X".into(),
                bid_px: "1".into(),
                ask_px: "3".into(),
                mid: "".into(),
                bid_sz: "".into(),
                ask_sz: "".into(),
                ts_ns: 1,
            }),
        );
        assert_eq!(s.quotes.len(), 1);
        assert!(s.quotes.contains_key("BTC-USD.X"));
    }

    #[test]
    fn effective_mid_prefers_mid_then_bidask() {
        let q = |mid: &str, bid: &str, ask: &str| QuoteUpdate {
            instrument_id: "X".into(),
            bid_px: bid.into(),
            ask_px: ask.into(),
            mid: mid.into(),
            bid_sz: "".into(),
            ask_sz: "".into(),
            ts_ns: 0,
        };
        assert_eq!(effective_mid(&q("5", "1", "3")).unwrap().to_string(), "5");
        assert_eq!(effective_mid(&q("", "1", "3")).unwrap().to_string(), "2");
        assert!(effective_mid(&q("", "", "")).is_none());
    }

    #[test]
    fn backoff_doubles_and_caps() {
        assert_eq!(backoff_delay_ms(0), 250);
        assert_eq!(backoff_delay_ms(1), 500);
        assert_eq!(backoff_delay_ms(10), 5000); // capped
    }

    #[test]
    fn subscribe_json_round_trips() {
        let v: serde_json::Value =
            serde_json::from_str(&subscribe_json(&["AAPL.US".into()])).unwrap();
        assert_eq!(v["type"], "subscribe");
        assert_eq!(v["instruments"][0], "AAPL.US");
    }
}
