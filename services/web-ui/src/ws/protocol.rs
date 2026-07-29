//! Pure, WASM-safe gateway WS protocol: parse the ServerMsg wire, fold
//! quotes, orders, and positions into MarketState, build the subscribe frame,
//! compute reconnect backoff. No web-sys / no I/O here — that lives in
//! socket.rs and stays untested-by-unit.
//!
//! `OrderUpdate` and `PositionUpdate` come from `contracts::ws` — one
//! definition shared with the gateway (CLAUDE.md principle #3). They used to
//! be `serde_json::Value` placeholders that `fold` dropped on the floor.
//! `QuoteUpdate` stays local on purpose: its `#[serde(default)]` posture
//! differs from the gateway's copy and unifying them is not this branch's
//! job (see `contracts::ws`'s module doc).

use contracts::ws::{OrderUpdate, PositionUpdate};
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

/// Server -> client frames.
///
/// `Snapshot` carries all three collections. It previously declared **only**
/// `quotes`, and serde ignores unknown fields by default — so a real
/// snapshot's `orders` and `positions` arrays were discarded here, at
/// deserialization, before `fold` ever ran. Adding them to `fold` alone would
/// have changed nothing; the fields had to exist first.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type")]
pub enum ServerMsg {
    #[serde(rename = "snapshot")]
    Snapshot {
        #[serde(default)]
        quotes: Vec<QuoteUpdate>,
        #[serde(default)]
        orders: Vec<OrderUpdate>,
        #[serde(default)]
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
    Error {
        #[serde(default)]
        message: String,
    },
}

/// Everything the socket knows right now.
///
/// `orders` is keyed by `order_id` — which *is* the `client_order_id` the
/// broker echoes back (`core-api/src/oms/state.rs::order_id_of`), not the
/// broker's own id. `positions` is keyed by `instrument_id` and holds the
/// **gateway's** Redis running net, which is one of three disagreeing
/// position numbers and is not the one a Close acts on (spec finding I3, and
/// see `contracts::ws::PositionUpdate`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MarketState {
    pub quotes: BTreeMap<String, QuoteUpdate>, // by instrument_id
    pub orders: BTreeMap<String, OrderUpdate>, // by order_id
    pub positions: BTreeMap<String, PositionUpdate>, // by instrument_id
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

/// Fold one message into state.
///
/// A delta (`Quote`/`Order`/`Position`) upserts its own key. A `Snapshot`
/// **replaces** every collection outright rather than merging into it (spec
/// finding I2): merging meant a reconnect could only add or update keys and
/// could never remove one, so an order canceled or expired while the socket
/// was down — or a position that went flat, or every row after a cancel-all —
/// stayed on screen indefinitely. The snapshot is the server's complete
/// current answer; anything absent from it no longer exists.
pub fn fold(mut state: MarketState, msg: ServerMsg) -> MarketState {
    match msg {
        ServerMsg::Quote(q) => {
            state.quotes.insert(q.instrument_id.clone(), q);
        }
        ServerMsg::Order(o) => {
            state.orders.insert(o.order_id.clone(), o);
        }
        ServerMsg::Position(p) => {
            state.positions.insert(p.instrument_id.clone(), p);
        }
        ServerMsg::Snapshot {
            quotes,
            orders,
            positions,
        } => {
            state.quotes = quotes
                .into_iter()
                .map(|q| (q.instrument_id.clone(), q))
                .collect();
            state.orders = orders
                .into_iter()
                .map(|o| (o.order_id.clone(), o))
                .collect();
            state.positions = positions
                .into_iter()
                .map(|p| (p.instrument_id.clone(), p))
                .collect();
        }
        ServerMsg::Pong | ServerMsg::Error { .. } => {}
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

    /// The real captured gateway frames (Task 4). Embedded at compile time,
    /// inside `#[cfg(test)]`, so nothing reaches the WASM bundle.
    const CAPTURED_FRAMES: &str =
        include_str!("../../../../crates/contracts/tests/fixtures/gateway_ws_frames.ndjson");

    fn order(order_id: &str, status: &str) -> OrderUpdate {
        OrderUpdate {
            order_id: order_id.into(),
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            status: status.into(),
            qty: "10".into(),
            filled_qty: "0".into(),
            avg_fill_px: "".into(),
            ts_ns: 1,
        }
    }

    fn position(instrument_id: &str, net_qty: &str) -> PositionUpdate {
        PositionUpdate {
            instrument_id: instrument_id.into(),
            net_qty: net_qty.into(),
        }
    }

    #[test]
    fn parses_a_typed_order_update() {
        let m: ServerMsg = serde_json::from_str(
            r#"{"type":"order.update","order_id":"o1","instrument_id":"AAPL.US","side":"buy","status":"filled","qty":"10","filled_qty":"10","avg_fill_px":"100.26","ts_ns":7}"#,
        )
        .unwrap();
        match m {
            ServerMsg::Order(o) => {
                assert_eq!(o.order_id, "o1");
                assert_eq!(o.status, "filled");
                assert_eq!(o.avg_fill_px, "100.26"); // decimal string, verbatim
            }
            other => panic!("wrong variant: {other:?}"),
        }
    }

    #[test]
    fn parses_a_typed_position_update() {
        let m: ServerMsg = serde_json::from_str(
            r#"{"type":"position.update","instrument_id":"BTC-USD.X","net_qty":"0.001"}"#,
        )
        .unwrap();
        match m {
            ServerMsg::Position(p) => {
                assert_eq!(p.instrument_id, "BTC-USD.X");
                assert_eq!(p.net_qty, "0.001");
            }
            other => panic!("wrong variant: {other:?}"),
        }
    }

    #[test]
    fn a_snapshot_keeps_its_orders_and_positions() {
        // The real defect: `Snapshot` had ONLY a `quotes` field, so serde
        // silently dropped these two arrays before `fold` ever saw them.
        let m: ServerMsg = serde_json::from_str(
            r#"{"type":"snapshot","quotes":[],
                "orders":[{"order_id":"o1","instrument_id":"AAPL.US","side":"buy","status":"accepted","qty":"10","filled_qty":"0","avg_fill_px":"","ts_ns":1}],
                "positions":[{"instrument_id":"AAPL.US","net_qty":"10"}]}"#,
        )
        .unwrap();
        match m {
            ServerMsg::Snapshot {
                orders, positions, ..
            } => {
                assert_eq!(orders.len(), 1);
                assert_eq!(positions.len(), 1);
            }
            other => panic!("wrong variant: {other:?}"),
        }
    }

    #[test]
    fn fold_keys_orders_by_order_id_and_positions_by_instrument() {
        let s = fold(MarketState::default(), ServerMsg::Order(order("o1", "new")));
        let s = fold(s, ServerMsg::Order(order("o2", "new")));
        let s = fold(s, ServerMsg::Position(position("AAPL.US", "10")));
        assert_eq!(s.orders.len(), 2);
        assert!(s.orders.contains_key("o1"));
        assert_eq!(s.positions.len(), 1);
        assert_eq!(s.positions["AAPL.US"].net_qty, "10");
    }

    #[test]
    fn a_later_delta_replaces_the_same_key() {
        let s = fold(MarketState::default(), ServerMsg::Order(order("o1", "new")));
        let s = fold(s, ServerMsg::Order(order("o1", "filled")));
        assert_eq!(s.orders.len(), 1);
        assert_eq!(s.orders["o1"].status, "filled");
    }

    #[test]
    fn a_snapshot_replaces_state_rather_than_merging_into_it() {
        // Finding I2, client half. Merging meant a reconnect could only ADD
        // or UPDATE keys, never REMOVE one — so a canceled order, an expired
        // order, or a position that went flat while the socket was down
        // stayed on screen forever.
        let stale = fold(
            MarketState::default(),
            ServerMsg::Order(order("gone", "accepted")),
        );
        let stale = fold(stale, ServerMsg::Position(position("SPY.US", "5")));
        let stale = fold(
            stale,
            ServerMsg::Quote(QuoteUpdate {
                instrument_id: "SPY.US".into(),
                bid_px: "1".into(),
                ask_px: "3".into(),
                mid: "".into(),
                bid_sz: "".into(),
                ask_sz: "".into(),
                ts_ns: 1,
            }),
        );
        assert_eq!(stale.orders.len(), 1);
        assert_eq!(stale.positions.len(), 1);
        assert_eq!(stale.quotes.len(), 1);

        let fresh = fold(
            stale,
            ServerMsg::Snapshot {
                quotes: Vec::new(),
                orders: vec![order("still-here", "new")],
                positions: Vec::new(),
            },
        );

        assert!(
            !fresh.orders.contains_key("gone"),
            "stale order survived a snapshot"
        );
        assert!(fresh.orders.contains_key("still-here"));
        assert_eq!(fresh.orders.len(), 1);
        assert!(
            fresh.positions.is_empty(),
            "stale position survived a snapshot"
        );
        assert!(fresh.quotes.is_empty(), "stale quote survived a snapshot");
    }

    #[test]
    fn folding_the_same_snapshot_twice_is_idempotent() {
        let snap = || ServerMsg::Snapshot {
            quotes: Vec::new(),
            orders: vec![order("o1", "new")],
            positions: vec![position("AAPL.US", "10")],
        };
        let once = fold(MarketState::default(), snap());
        let twice = fold(once.clone(), snap());
        assert_eq!(once, twice);
    }

    #[test]
    fn pong_and_error_leave_state_untouched() {
        let s = fold(MarketState::default(), ServerMsg::Order(order("o1", "new")));
        let after_pong = fold(s.clone(), ServerMsg::Pong);
        assert_eq!(after_pong, s);
        let after_error = fold(
            s.clone(),
            ServerMsg::Error {
                message: "bad frame".into(),
            },
        );
        assert_eq!(after_error, s);
    }

    #[test]
    fn every_captured_gateway_frame_parses_and_folds() {
        // Real captured frames, never hand-written
        // (crates/contracts/tests/fixtures/PROVENANCE.md).
        let mut state = MarketState::default();
        let mut seen = 0usize;
        for (i, line) in CAPTURED_FRAMES.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let parsed: ServerMsg = serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("line {}: {e}: {line}", i + 1));
            state = fold(state, parsed);
            seen += 1;
        }
        assert!(seen > 0, "captured fixture has no frames");
    }

    #[test]
    fn a_captured_snapshot_loses_no_row_to_serde() {
        // This is the exact bug, pinned against the real wire: count the rows
        // in the raw JSON, then count them after deserialization. They must
        // match. Holds for an empty capture too (0 == 0), and becomes a real
        // regression guard the moment a populated snapshot is captured.
        for (i, line) in CAPTURED_FRAMES.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let raw: serde_json::Value = serde_json::from_str(line).unwrap();
            if raw["type"] != "snapshot" {
                continue;
            }
            let raw_orders = raw["orders"].as_array().map(|a| a.len()).unwrap_or(0);
            let raw_positions = raw["positions"].as_array().map(|a| a.len()).unwrap_or(0);
            let raw_quotes = raw["quotes"].as_array().map(|a| a.len()).unwrap_or(0);

            match serde_json::from_str::<ServerMsg>(line).unwrap() {
                ServerMsg::Snapshot {
                    quotes,
                    orders,
                    positions,
                } => {
                    assert_eq!(orders.len(), raw_orders, "line {}: orders lost", i + 1);
                    assert_eq!(
                        positions.len(),
                        raw_positions,
                        "line {}: positions lost",
                        i + 1
                    );
                    assert_eq!(quotes.len(), raw_quotes, "line {}: quotes lost", i + 1);
                }
                other => panic!("line {}: snapshot parsed as {other:?}", i + 1),
            }
        }
    }
}
