//! Wire types for the client websocket. Money fields are decimal strings,
//! passed through verbatim from the bus payloads (never parsed to float). The
//! internally-tagged `type` uses the dotted event names the client keys on.

use serde::{Deserialize, Serialize};

use contracts::proto::market::{CryptoMid, Quote};
use contracts::proto::orders::OrderEvent;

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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OrderUpdate {
    pub order_id: String,
    pub instrument_id: String,
    pub side: String,
    pub status: String,
    pub qty: String,
    pub filled_qty: String,
    pub avg_fill_px: String,
    pub ts_ns: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PositionUpdate {
    pub instrument_id: String,
    pub net_qty: String,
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

pub fn side_str(side: i32) -> &'static str {
    match side {
        1 => "buy",
        2 => "sell",
        _ => "",
    }
}

pub fn status_str(status: i32) -> &'static str {
    match status {
        1 => "new",
        2 => "accepted",
        3 => "partially_filled",
        4 => "filled",
        5 => "canceled",
        6 => "rejected",
        7 => "expired",
        _ => "",
    }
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
        side: side_str(e.side).to_string(),
        status: status_str(e.status).to_string(),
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
    fn side_and_status_maps() {
        assert_eq!(side_str(1), "buy");
        assert_eq!(side_str(2), "sell");
        assert_eq!(side_str(0), "");
        assert_eq!(status_str(4), "filled");
        assert_eq!(status_str(3), "partially_filled");
        assert_eq!(status_str(99), "");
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
