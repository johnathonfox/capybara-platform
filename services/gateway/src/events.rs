//! Wire types for the client websocket. Money fields are decimal strings,
//! passed through verbatim from the bus payloads (never parsed to float). The
//! internally-tagged `type` uses the dotted event names the client keys on.
//!
//! `OrderUpdate` and `PositionUpdate` are **re-exported from
//! `contracts::ws`**, not defined here: web-ui deserializes the same two
//! shapes, and CLAUDE.md principle #3 puts one definition under `contracts/`
//! rather than two that drift. `QuoteUpdate` and `ServerMsg` stay local —
//! `ServerMsg`'s variant set is server-side (it doubles as the in-process
//! broadcast payload), and web-ui's `QuoteUpdate` has a deliberately
//! different `#[serde(default)]` posture.

use serde::{Deserialize, Serialize};

use contracts::proto::market::{CryptoMid, Quote};
use contracts::proto::orders::OrderEvent;
use contracts::ws::{side_wire, status_wire};
pub use contracts::ws::{OrderUpdate, PositionUpdate};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QuoteUpdate {
    pub instrument_id: String,
    pub bid_px: String,
    pub bid_sz: String,
    pub ask_px: String,
    pub ask_sz: String,
    pub mid: String,
    pub ts_ns: i64,
}

/// Server → client. Internally tagged; the delta variants double as the
/// broadcast payload (only Quote/Order/Position are ever broadcast).
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type")]
pub enum ServerMsg {
    #[serde(rename = "snapshot")]
    Snapshot {
        quotes: Vec<QuoteUpdate>,
        orders: Vec<OrderUpdate>,
        positions: Vec<PositionUpdate>,
        /// True when `snapshot::build` could not fully read the order and/or
        /// position book from Redis — `orders`/`positions` above may be
        /// truncated. See `snapshot`'s module doc (final whole-branch
        /// review, IMPORTANT 1). Always explicitly set by `snapshot::build`;
        /// `#[serde(default)]` on the client's copy of this shape
        /// (`web-ui/src/ws/protocol.rs`) is what keeps the pre-existing
        /// golden fixture and any older gateway parsing.
        partial: bool,
    },
    #[serde(rename = "quote.update")]
    Quote(QuoteUpdate),
    #[serde(rename = "order.update")]
    Order(OrderUpdate),
    #[serde(rename = "position.update")]
    Position(PositionUpdate),
    #[serde(rename = "pong")]
    Pong,
    #[serde(rename = "error")]
    Error { message: String },
}

/// Client → server.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type")]
pub enum ClientMsg {
    #[serde(rename = "subscribe")]
    Subscribe { instruments: Vec<String> },
    #[serde(rename = "ping")]
    Ping,
}

pub fn quote_from_proto(q: &Quote) -> QuoteUpdate {
    QuoteUpdate {
        instrument_id: q.instrument_id.clone(),
        bid_px: q.bid_px.clone(),
        bid_sz: q.bid_sz.clone(),
        ask_px: q.ask_px.clone(),
        ask_sz: q.ask_sz.clone(),
        mid: String::new(),
        ts_ns: q.ts_event_ns,
    }
}

pub fn mid_from_proto(cm: &CryptoMid) -> QuoteUpdate {
    QuoteUpdate {
        instrument_id: cm.instrument_id.clone(),
        bid_px: String::new(),
        bid_sz: String::new(),
        ask_px: String::new(),
        ask_sz: String::new(),
        mid: cm.mid.clone(),
        ts_ns: cm.ts_ns,
    }
}

pub fn order_from_proto(e: &OrderEvent) -> OrderUpdate {
    OrderUpdate {
        order_id: e.order_id.clone(),
        instrument_id: e.instrument_id.clone(),
        side: side_wire(e.side),
        status: status_wire(e.status),
        qty: e.qty.clone(),
        filled_qty: e.filled_qty.clone(),
        avg_fill_px: e.avg_fill_px.clone(),
        ts_ns: e.ts_ns,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_subscribe_parses() {
        let m: ClientMsg =
            serde_json::from_str(r#"{"type":"subscribe","instruments":["AAPL.US","BTC-USD.X"]}"#)
                .unwrap();
        match m {
            ClientMsg::Subscribe { instruments } => assert_eq!(instruments.len(), 2),
            _ => panic!("wrong variant"),
        }
        assert!(matches!(
            serde_json::from_str::<ClientMsg>(r#"{"type":"ping"}"#).unwrap(),
            ClientMsg::Ping
        ));
    }

    #[test]
    fn quote_update_serializes_with_dotted_type_and_decimal_strings() {
        let q = QuoteUpdate {
            instrument_id: "AAPL.US".into(),
            bid_px: "100.25".into(),
            bid_sz: "5".into(),
            ask_px: "100.27".into(),
            ask_sz: "8".into(),
            mid: String::new(),
            ts_ns: 42,
        };
        let v = serde_json::to_value(ServerMsg::Quote(q)).unwrap();
        assert_eq!(v["type"], "quote.update");
        assert_eq!(v["bid_px"], "100.25"); // string, not number
        assert_eq!(v["ts_ns"], 42);
    }

    #[test]
    fn order_and_position_types() {
        let o = ServerMsg::Order(OrderUpdate {
            order_id: "o1".into(),
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            status: "filled".into(),
            qty: "10".into(),
            filled_qty: "10".into(),
            avg_fill_px: "100.26".into(),
            ts_ns: 7,
        });
        assert_eq!(serde_json::to_value(o).unwrap()["type"], "order.update");
        let p = ServerMsg::Position(PositionUpdate {
            instrument_id: "AAPL.US".into(),
            net_qty: "10".into(),
        });
        assert_eq!(serde_json::to_value(p).unwrap()["type"], "position.update");
    }

    #[test]
    fn an_order_event_maps_its_enums_through_the_shared_wire_spelling() {
        use contracts::proto::orders::OrderEvent;
        let ev = |side: i32, status: i32| OrderEvent {
            order_id: "o1".into(),
            broker_order_id: String::new(),
            account_id: String::new(),
            instrument_id: "AAPL.US".into(),
            side,
            status,
            origin: 1,
            strategy_id: String::new(),
            qty: "10".into(),
            filled_qty: "10".into(),
            limit_px: String::new(),
            avg_fill_px: "100.26".into(),
            reason: String::new(),
            ts_ns: 7,
        };

        let known = order_from_proto(&ev(1, 4));
        assert_eq!(known.side, "buy");
        assert_eq!(known.status, "filled");

        // Finding I7: an out-of-range enum used to become "", which the
        // client could not tell from an absent field, and which then made the
        // order contribute nothing to the net position. It now carries the
        // number through.
        let unknown = order_from_proto(&ev(99, 99));
        assert_eq!(unknown.side, "99");
        assert_eq!(unknown.status, "99");
        assert!(!unknown.side.is_empty());
        assert!(!unknown.status.is_empty());
    }

    #[test]
    fn crypto_mid_maps_into_a_quote_update() {
        use contracts::proto::market::CryptoMid;
        let cm = CryptoMid {
            instrument_id: "BTC-USD.X".into(),
            ts_ns: 5,
            mid: "64000.00".into(),
            venue_deviation_bps: "1.2".into(),
            venue_count: 3,
        };
        let q = mid_from_proto(&cm);
        assert_eq!(q.mid, "64000.00");
        assert!(q.bid_px.is_empty() && q.ask_px.is_empty());
        assert_eq!(q.ts_ns, 5);
    }
}
