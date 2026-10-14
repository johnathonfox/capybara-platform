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
//!
//! This file's `web/src/...` citation below points at the legacy React app,
//! deleted in SP5; its last state is preserved at commit `be6220a`.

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

impl QuoteUpdate {
    /// Layer this delta over the row already held for the same instrument,
    /// keeping any field this delta does not carry.
    ///
    /// Mirrors `gateway::events::QuoteUpdate::merged_over`. The duplication is
    /// the same deliberate split as the type itself (see the gateway's
    /// `events.rs` module doc): web-ui's copy exists so every money field can
    /// be `#[serde(default)]`, and that posture is exactly what makes an empty
    /// string mean "absent" here.
    ///
    /// `ts_ns` takes the later of the two — the row is a composite of two
    /// observations, and the freshest is what a staleness check should judge.
    pub fn merged_over(mut self, prior: &QuoteUpdate) -> QuoteUpdate {
        fn keep(incoming: &mut String, prior: &str) {
            if incoming.is_empty() {
                incoming.push_str(prior);
            }
        }
        keep(&mut self.bid_px, &prior.bid_px);
        keep(&mut self.bid_sz, &prior.bid_sz);
        keep(&mut self.ask_px, &prior.ask_px);
        keep(&mut self.ask_sz, &prior.ask_sz);
        keep(&mut self.mid, &prior.mid);
        self.ts_ns = self.ts_ns.max(prior.ts_ns);
        self
    }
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
        /// True when the gateway could not fully read the order and/or
        /// position book from Redis while building this snapshot — the
        /// arrays above may be truncated (final whole-branch review,
        /// IMPORTANT 1; see gateway `snapshot`'s module doc). `#[serde(default)]`
        /// so a gateway that predates this field — and the captured golden
        /// fixture, which does — still parses; a frame with no `partial` key
        /// is treated as `false`, i.e. complete, which is the historical
        /// behavior and the only sane default (a client that can't tell
        /// must not manufacture a warning that never existed).
        #[serde(default)]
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
    /// True from the most recently folded snapshot's `partial` flag: the
    /// gateway could not fully read the order/position book from Redis, so
    /// `orders`/`positions` may be missing rows that are actually live
    /// (final whole-branch review, IMPORTANT 1). A delta frame carries no
    /// completeness information and never changes this — it reflects "as of
    /// the last snapshot", not "still true this instant". Screens surface
    /// this as a visible warning (`screens::trading`) rather than let an
    /// operator mistake a truncated read for a flat book.
    pub partial: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Connecting,
    Open,
    Reconnecting,
    /// The gateway kept refusing the upgrade and `GET /auth/me` says there is
    /// no session (gap #52). Retrying cannot help; signing in again can. Used
    /// to look exactly like an endless "reconnecting…".
    SignedOut,
}

/// Whether the reconnect loop should ask core-api if the session is still
/// alive before trying again: every third consecutive failure to open. A
/// refused upgrade (401) and a gateway that is down look identical from the
/// browser; only the session check tells them apart.
pub fn should_recheck_session(failed_attempts: u32) -> bool {
    failed_attempts > 0 && failed_attempts.is_multiple_of(3)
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
/// A delta (`Quote`/`Position`) upserts its own key unconditionally.
/// `Order` upserts too, but only when the incoming `ts_ns` is greater than
/// or equal to whatever row is already there — this mirrors
/// `trading::blotter::merge_orders`'s own `ts_ns` guard, which exists
/// because a delta dequeued before a snapshot can be delivered after it and
/// must not regress a status the snapshot already advanced past. Self
/// -healing (the next fresher delta or snapshot corrects it), but there is
/// no reason for `fold` to violate the rule its own merge enforces one layer
/// up. `PositionUpdate` carries no `ts_ns` (see `contracts::ws::PositionUpdate`)
/// so the `Position` arm has no equivalent guard to apply — that is a real
/// asymmetry in the wire types, not an inconsistency to "fix" here.
///
/// A `Snapshot` **replaces** `quotes` outright (spec finding I2): merging
/// meant a reconnect could only add or update keys and could never remove
/// one, so a quote for an instrument no longer subscribed would linger.
/// `orders` and `positions` behave the same way *unless* the snapshot is
/// `partial`: a snapshot's `partial` flag means the gateway could not fully
/// read one or both collections from Redis (final whole-branch review,
/// IMPORTANT 1) — replacing on a partial read would make a transient Redis
/// blip look identical to "every order the operator had is gone." A partial
/// snapshot instead upserts whatever rows it *did* manage to read and keeps
/// everything else exactly as it was; losing a real row is worse than
/// showing a slightly stale one. A non-partial (the common case) snapshot
/// still replaces, so a canceled order, an expired order, a position that
/// went flat, or every row after a cancel-all still clears correctly once
/// the server can actually vouch for the full list.
pub fn fold(mut state: MarketState, msg: ServerMsg) -> MarketState {
    match msg {
        ServerMsg::Quote(q) => {
            // Layered over the existing row, not replacing it. A quote delta
            // carries bid/ask with `mid` empty (`md.quotes.v1`) or `mid` with
            // bid/ask empty (`md.crypto_mid.v1`), so a plain insert had each
            // kind blank the other's cells and a crypto row could never show
            // bid, ask and mid at once — the missing ones rendered as an
            // em-dash, identical to data that had never arrived.
            //
            // Empty means "this delta says nothing about that field", which is
            // exactly how the gateway encodes it. Nothing is derived across
            // fields, so `price_cell_does_not_fabricate_bid_ask_from_a_mid_only_quote`
            // still holds: a cell stays empty until a producer supplies it.
            let merged = match state.quotes.get(&q.instrument_id) {
                Some(prior) => q.merged_over(prior),
                None => q,
            };
            state.quotes.insert(merged.instrument_id.clone(), merged);
        }
        ServerMsg::Order(o) => {
            let is_fresh = state
                .orders
                .get(&o.order_id)
                .map(|prior| o.ts_ns >= prior.ts_ns)
                .unwrap_or(true);
            if is_fresh {
                state.orders.insert(o.order_id.clone(), o);
            }
        }
        ServerMsg::Position(p) => {
            // No `ts_ns`-guard here on purpose: `PositionUpdate` has no
            // `ts_ns` field to compare (contracts::ws::PositionUpdate). Do
            // not "fix" this to match the Order arm above without first
            // adding a ts_ns to the wire type — there is nothing to guard on
            // yet.
            state.positions.insert(p.instrument_id.clone(), p);
        }
        ServerMsg::Snapshot {
            quotes,
            orders,
            positions,
            partial,
        } => {
            state.quotes = quotes
                .into_iter()
                .map(|q| (q.instrument_id.clone(), q))
                .collect();
            if partial {
                for o in orders {
                    state.orders.insert(o.order_id.clone(), o);
                }
                for p in positions {
                    state.positions.insert(p.instrument_id.clone(), p);
                }
            } else {
                state.orders = orders
                    .into_iter()
                    .map(|o| (o.order_id.clone(), o))
                    .collect();
                state.positions = positions
                    .into_iter()
                    .map(|p| (p.instrument_id.clone(), p))
                    .collect();
            }
            state.partial = partial;
        }
        ServerMsg::Pong | ServerMsg::Error { .. } => {}
    }
    state
}

pub fn subscribe_json(instruments: &[String]) -> String {
    serde_json::json!({ "type": "subscribe", "instruments": instruments }).to_string()
}

/// Client keepalive frame: `{"type":"ping"}`. Matches the gateway's
/// `ClientMsg::Ping` exactly (`services/gateway/src/events.rs` — internally
/// tagged on `type` via `#[serde(tag = "type")]`, variant renamed `"ping"`),
/// which the connection handler answers with `ServerMsg::Pong`
/// (`services/gateway/src/ws.rs:197-201`). React sent this every 20s
/// (`web/src/ws/GatewayClient.ts:33,57`) to keep idle-timeout intermediaries
/// (an ingress, a load balancer, a corporate proxy) from dropping a quiet
/// socket; Dioxus's only outbound frame was `subscribe_json`, which never
/// repeats. The gateway itself imposes no idle timeout, so the prior
/// omission was not fatal, but it was still an undocumented gap — see
/// `socket.rs`'s `use_gateway` doc for where the timer that calls this
/// lives.
pub fn ping_json() -> String {
    serde_json::json!({ "type": "ping" }).to_string()
}

/// Reconnect backoff: 250ms doubling, capped at 5s. attempt starts at 0.
pub fn backoff_delay_ms(attempt: u32) -> u64 {
    let shifted = 250u64.saturating_mul(1u64 << attempt.min(5));
    shifted.min(5000)
}

#[cfg(test)]
mod session_recheck_tests {
    use super::should_recheck_session;

    #[test]
    fn the_session_is_rechecked_every_third_failure_not_on_the_first() {
        assert!(!should_recheck_session(0));
        assert!(!should_recheck_session(1));
        assert!(should_recheck_session(3));
        assert!(should_recheck_session(6));
        assert!(!should_recheck_session(7));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real-world sequence: `md.quotes.v1` supplies bid/ask with an empty
    /// `mid`, then `md.crypto_mid.v1` supplies a `mid` with empty bid/ask.
    /// Before the merge, the second delta blanked the first's cells and the
    /// Dashboard showed a crypto row with a mid and two em-dashes — observed
    /// live on 2026-08-11 with real Coinbase/Kraken data.
    #[test]
    fn a_mid_delta_does_not_erase_the_bid_and_ask_it_arrives_after() {
        let s = fold(
            MarketState::default(),
            ServerMsg::Quote(QuoteUpdate {
                instrument_id: "BTC-USD.X".into(),
                bid_px: "63592.84".into(),
                bid_sz: "0.13".into(),
                ask_px: "63592.85".into(),
                ask_sz: "1.51".into(),
                mid: String::new(),
                ts_ns: 10,
            }),
        );
        let s = fold(
            s,
            ServerMsg::Quote(QuoteUpdate {
                instrument_id: "BTC-USD.X".into(),
                bid_px: String::new(),
                bid_sz: String::new(),
                ask_px: String::new(),
                ask_sz: String::new(),
                mid: "63592.845".into(),
                ts_ns: 20,
            }),
        );
        let row = s.quotes.get("BTC-USD.X").unwrap();
        assert_eq!(row.bid_px, "63592.84", "bid survived the mid-only delta");
        assert_eq!(row.ask_px, "63592.85", "ask survived the mid-only delta");
        assert_eq!(row.mid, "63592.845");
        assert_eq!(row.ts_ns, 20, "freshest observation wins the timestamp");
    }

    /// And the other order, since either topic can arrive first.
    #[test]
    fn a_bid_ask_delta_does_not_erase_an_earlier_mid() {
        let s = fold(
            MarketState::default(),
            ServerMsg::Quote(QuoteUpdate {
                instrument_id: "ETH-USD.X".into(),
                bid_px: String::new(),
                bid_sz: String::new(),
                ask_px: String::new(),
                ask_sz: String::new(),
                mid: "1884.07".into(),
                ts_ns: 5,
            }),
        );
        let s = fold(
            s,
            ServerMsg::Quote(QuoteUpdate {
                instrument_id: "ETH-USD.X".into(),
                bid_px: "1880.81".into(),
                bid_sz: "2".into(),
                ask_px: "1880.89".into(),
                ask_sz: "3".into(),
                mid: String::new(),
                ts_ns: 6,
            }),
        );
        let row = s.quotes.get("ETH-USD.X").unwrap();
        assert_eq!(row.mid, "1884.07", "mid survived the bid/ask delta");
        assert_eq!(row.bid_px, "1880.81");
        assert_eq!(row.ask_px, "1880.89");
    }

    /// Merging must not resurrect a value the producer has moved past: a
    /// non-empty field always wins over the prior one, however stale-looking.
    #[test]
    fn a_populated_field_overwrites_rather_than_merges() {
        let s = fold(
            MarketState::default(),
            ServerMsg::Quote(QuoteUpdate {
                instrument_id: "BTC-USD.X".into(),
                bid_px: "1".into(),
                bid_sz: "1".into(),
                ask_px: "2".into(),
                ask_sz: "1".into(),
                mid: "1.5".into(),
                ts_ns: 1,
            }),
        );
        let s = fold(
            s,
            ServerMsg::Quote(QuoteUpdate {
                instrument_id: "BTC-USD.X".into(),
                bid_px: "9".into(),
                bid_sz: "9".into(),
                ask_px: "10".into(),
                ask_sz: "9".into(),
                mid: "9.5".into(),
                ts_ns: 2,
            }),
        );
        let row = s.quotes.get("BTC-USD.X").unwrap();
        assert_eq!((row.bid_px.as_str(), row.ask_px.as_str()), ("9", "10"));
        assert_eq!(row.mid, "9.5");
    }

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

    #[test]
    fn ping_json_matches_the_gateway_clientmsg_ping_shape() {
        // The gateway's `ClientMsg` (services/gateway/src/events.rs) is
        // `#[serde(tag = "type")]` with `Ping` renamed to `"ping"` and no
        // other fields — so the wire frame is exactly `{"type":"ping"}`,
        // nothing more.
        let v: serde_json::Value = serde_json::from_str(&ping_json()).unwrap();
        assert_eq!(v["type"], "ping");
        assert_eq!(
            v.as_object().unwrap().len(),
            1,
            "ping frame must carry no fields beyond type"
        );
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
                partial: false,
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
            partial: false,
        };
        let once = fold(MarketState::default(), snap());
        let twice = fold(once.clone(), snap());
        assert_eq!(once, twice);
    }

    #[test]
    fn a_partial_snapshot_does_not_wipe_existing_orders_or_positions() {
        // IMPORTANT 1 (final whole-branch review): a transient Redis failure
        // used to make the gateway ship `orders: []` with no signal, and a
        // replacing `fold` would then wipe a live order off the operator's
        // screen — indistinguishable from a genuinely flat book. A `partial`
        // snapshot must merge instead of replace.
        let live = fold(
            MarketState::default(),
            ServerMsg::Order(order("o1", "accepted")),
        );
        let live = fold(live, ServerMsg::Position(position("AAPL.US", "10")));
        assert_eq!(live.orders.len(), 1);
        assert_eq!(live.positions.len(), 1);

        let after_partial = fold(
            live,
            ServerMsg::Snapshot {
                quotes: Vec::new(),
                orders: Vec::new(),
                positions: Vec::new(),
                partial: true,
            },
        );

        assert!(
            after_partial.orders.contains_key("o1"),
            "a partial snapshot must not wipe a real order"
        );
        assert!(
            after_partial.positions.contains_key("AAPL.US"),
            "a partial snapshot must not wipe a real position"
        );
        assert!(after_partial.partial, "the partial flag must be recorded");
    }

    #[test]
    fn a_partial_snapshot_still_upserts_the_rows_it_did_read() {
        let base = fold(
            MarketState::default(),
            ServerMsg::Order(order("o1", "accepted")),
        );
        let mut fresher = order("o1", "filled");
        fresher.ts_ns = 9;
        let after_partial = fold(
            base,
            ServerMsg::Snapshot {
                quotes: Vec::new(),
                orders: vec![fresher, order("o2", "new")],
                positions: Vec::new(),
                partial: true,
            },
        );
        assert_eq!(after_partial.orders.len(), 2);
        assert_eq!(after_partial.orders["o1"].status, "filled");
        assert!(after_partial.orders.contains_key("o2"));
    }

    #[test]
    fn a_non_partial_empty_snapshot_still_clears_orders_and_positions() {
        // The canceled/flattened case Task 5 exists for: this must not
        // regress just because a partial snapshot now merges instead of
        // replacing.
        let live = fold(
            MarketState::default(),
            ServerMsg::Order(order("o1", "accepted")),
        );
        let live = fold(live, ServerMsg::Position(position("AAPL.US", "10")));

        let after_full = fold(
            live,
            ServerMsg::Snapshot {
                quotes: Vec::new(),
                orders: Vec::new(),
                positions: Vec::new(),
                partial: false,
            },
        );

        assert!(
            after_full.orders.is_empty(),
            "a genuinely complete empty snapshot must still clear orders"
        );
        assert!(
            after_full.positions.is_empty(),
            "a genuinely complete empty snapshot must still clear positions"
        );
        assert!(!after_full.partial);
    }

    #[test]
    fn a_snapshot_missing_the_partial_field_parses_as_not_partial() {
        // Backward compatibility: the captured golden fixture predates this
        // field, and so does any gateway that hasn't deployed it yet.
        let m: ServerMsg =
            serde_json::from_str(r#"{"type":"snapshot","quotes":[],"orders":[],"positions":[]}"#)
                .unwrap();
        match m {
            ServerMsg::Snapshot { partial, .. } => assert!(!partial),
            other => panic!("wrong variant: {other:?}"),
        }
    }

    #[test]
    fn fold_order_delta_is_ts_ns_guarded_like_merge_orders() {
        // Minor 2 (final whole-branch review): `fold`'s Order arm must
        // follow the same rule `trading::blotter::merge_orders` already
        // enforces — a delta dequeued before a snapshot but delivered after
        // it must not regress a fresher status.
        let mut fresher = order("o1", "filled");
        fresher.ts_ns = 9;
        let s = fold(MarketState::default(), ServerMsg::Order(fresher));

        let mut stale = order("o1", "accepted");
        stale.ts_ns = 1;
        let s = fold(s, ServerMsg::Order(stale));

        assert_eq!(
            s.orders["o1"].status, "filled",
            "a stale delta must not regress a fresher order"
        );
    }

    #[test]
    fn fold_order_delta_with_equal_ts_ns_still_overwrites() {
        let mut first = order("o1", "accepted");
        first.ts_ns = 5;
        let s = fold(MarketState::default(), ServerMsg::Order(first));

        let mut same_ts = order("o1", "filled");
        same_ts.ts_ns = 5;
        let s = fold(s, ServerMsg::Order(same_ts));

        assert_eq!(s.orders["o1"].status, "filled");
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
                    ..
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
