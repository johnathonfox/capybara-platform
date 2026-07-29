//! Shared client-websocket wire types for the order path.
//!
//! CLAUDE.md principle #3 makes `contracts/` the source of truth for anything
//! that crosses a process boundary. Before this module the gateway
//! (`services/gateway/src/events.rs`) and web-ui
//! (`services/web-ui/src/ws/protocol.rs`) each hand-maintained their own
//! shape for the same two entities, and web-ui's was a `serde_json::Value`
//! placeholder that silently discarded every frame. These structs are now the
//! single definition both sides use.
//!
//! **WASM.** This module must keep compiling for `wasm32-unknown-unknown`
//! with `--no-default-features`: `services/web-ui/Cargo.toml` depends on this
//! crate with `default-features = false` to keep `jsonschema` (the only
//! WASM-unsafe dependency, behind the `validation` feature) out of the
//! browser bundle. Nothing here may reach for a gated dependency, the
//! filesystem, a clock, or the network.
//!
//! **Money is never a float** (CLAUDE.md principle #4): every price and size
//! below is a decimal string, passed through verbatim from the bus payload.
//! Parse to `rust_decimal::Decimal` at the point of arithmetic, never here.
//!
//! **Two vocabularies.** The gateway spells enums in lowercase dotted-event
//! style (`"buy"`, `"partially_filled"`); core-api's `GET /orders` spells them
//! with the proto `as_str_name()` constants (`"BUY"`, `"PARTIALLY_FILLED"`,
//! and `"STATUS_UNSPECIFIED"` for the zero value). A UI merging both sources
//! must collapse them, so [`canonical_side`] and [`canonical_status`] live
//! here rather than in a render function.
//!
//! **`QuoteUpdate` is deliberately not shared.** web-ui's copy marks every
//! money field `#[serde(default)]` and the gateway's does not; unifying them
//! would change the shipped quote path's parse behavior for no Branch 2
//! benefit. If that ever becomes worth doing, it is its own change.

use serde::{Deserialize, Serialize};

use crate::proto::orders::{Side as ProtoSide, Status as ProtoStatus};

/// The canonical wire spelling of a buy.
pub const SIDE_BUY: &str = "buy";
/// The canonical wire spelling of a sell.
pub const SIDE_SELL: &str = "sell";

/// One order's latest state, as broadcast on the client websocket
/// (`order.update`) and carried in the `snapshot` frame's `orders` array.
///
/// `order_id` is *our* id — the `client_order_id` the broker echoes back (see
/// `services/core-api/src/oms/state.rs::order_id_of`), not the broker's own
/// id. `side` and `status` are the wire spellings produced by [`side_wire`]
/// and [`status_wire`].
///
/// Identity fields (`order_id`, `instrument_id`, `ts_ns`) are required: a
/// frame missing one cannot be keyed or ordered, so it is a parse failure
/// rather than a blank row. Every money field defaults to the empty string so
/// one absent value degrades a cell, never the whole row.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OrderUpdate {
    pub order_id: String,
    pub instrument_id: String,
    #[serde(default)]
    pub side: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub qty: String,
    #[serde(default)]
    pub filled_qty: String,
    #[serde(default)]
    pub avg_fill_px: String,
    pub ts_ns: i64,
}

/// One instrument's net position as the **gateway** computes it: a Redis
/// running net accumulated from the order events this gateway process has
/// personally observed.
///
/// This is one of three disagreeing numbers (spec finding I3) and it is *not*
/// the one a Close acts on. `POST /positions/{id}/close` reads the Postgres
/// ledger (`core-api/src/submit/db.rs::net_position`); broker truth comes from
/// `GET /positions`. Any UI that renders this beside a Close affordance must
/// say which number is which — see `services/web-ui/src/trading/positions.rs`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PositionUpdate {
    pub instrument_id: String,
    #[serde(default)]
    pub net_qty: String,
}

/// A side this build understands. Deliberately has no `Unknown` variant and
/// no `Default`: position arithmetic takes this type, so a caller cannot
/// obtain one for a value it does not understand and therefore cannot score
/// an unrecognized side as zero (spec finding I7). The fallible parse is
/// [`OrderSide::from_wire`], and its `None` must be handled explicitly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderSide {
    Buy,
    Sell,
}

impl OrderSide {
    /// Parse a wire side from either vocabulary. `None` for anything else —
    /// including `""`, `"unspecified"`, and the numeric fallback string an
    /// unknown proto enum produces via [`side_wire`].
    pub fn from_wire(raw: &str) -> Option<OrderSide> {
        match canonical_side(raw).as_str() {
            SIDE_BUY => Some(OrderSide::Buy),
            SIDE_SELL => Some(OrderSide::Sell),
            _ => None,
        }
    }

    /// The canonical wire spelling.
    pub fn as_wire(self) -> &'static str {
        match self {
            OrderSide::Buy => SIDE_BUY,
            OrderSide::Sell => SIDE_SELL,
        }
    }
}

/// Lowercase and strip the proto enum's type prefix, collapsing core-api's
/// `as_str_name()` spelling onto the gateway's. An unrecognized value is
/// returned lowercased but otherwise verbatim — **never** blanked, so an
/// operator sees `99` rather than an empty cell.
pub fn canonical_side(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    lower.strip_prefix("side_").unwrap_or(&lower).to_string()
}

/// Lowercase and strip the proto enum's type prefix. See [`canonical_side`].
///
/// Only `Status::Unspecified`'s `as_str_name()` actually carries the
/// `STATUS_` prefix (the rest are bare, e.g. `Filled` -> `"FILLED"`), which
/// mirrors `core-api/src/submit/orders.rs::parse_status_filter`.
pub fn canonical_status(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    lower.strip_prefix("status_").unwrap_or(&lower).to_string()
}

/// The wire spelling for a proto `Side` int.
///
/// An int outside the known range falls back to the **number**, never the
/// empty string (spec finding I7): the value survives to the operator's
/// screen unprettified instead of vanishing into something indistinguishable
/// from an absent field. This matches core-api's existing behavior
/// (`submit/orders.rs::side_name`, and its
/// `unknown_enum_int_falls_back_to_number_not_dropped` test).
///
/// Driven off the proto enum rather than a hand-written match so a value
/// added to `contracts/proto/orders.proto` gets a name here for free.
pub fn side_wire(v: i32) -> String {
    ProtoSide::try_from(v)
        .map(|s| canonical_side(s.as_str_name()))
        .unwrap_or_else(|_| v.to_string())
}

/// The wire spelling for a proto `Status` int. Same number-fallback rule as
/// [`side_wire`].
pub fn status_wire(v: i32) -> String {
    ProtoStatus::try_from(v)
        .map(|s| canonical_status(s.as_str_name()))
        .unwrap_or_else(|_| v.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_sides_and_statuses_render_the_gateway_wire_spelling() {
        assert_eq!(side_wire(1), "buy");
        assert_eq!(side_wire(2), "sell");
        assert_eq!(status_wire(1), "new");
        assert_eq!(status_wire(2), "accepted");
        assert_eq!(status_wire(3), "partially_filled");
        assert_eq!(status_wire(4), "filled");
        assert_eq!(status_wire(5), "canceled");
        assert_eq!(status_wire(6), "rejected");
        assert_eq!(status_wire(7), "expired");
    }

    #[test]
    fn an_unknown_enum_int_falls_back_to_the_number_never_the_empty_string() {
        // Finding I7. The gateway used to emit "" here, indistinguishable on
        // the client from a genuinely absent field. core-api already falls
        // back to the number (submit/orders.rs::side_name); this matches it.
        assert_eq!(side_wire(99), "99");
        assert_eq!(side_wire(-1), "-1");
        assert_eq!(status_wire(99), "99");
        assert!(!side_wire(99).is_empty());
        assert!(!status_wire(99).is_empty());
    }

    #[test]
    fn the_proto_zero_value_renders_as_unspecified_not_as_empty() {
        assert_eq!(side_wire(0), "unspecified");
        assert_eq!(status_wire(0), "unspecified");
    }

    #[test]
    fn both_vocabularies_canonicalize_to_the_gateway_spelling() {
        // core-api's spelling (proto as_str_name).
        assert_eq!(canonical_side("BUY"), "buy");
        assert_eq!(canonical_side("SIDE_UNSPECIFIED"), "unspecified");
        assert_eq!(canonical_status("FILLED"), "filled");
        assert_eq!(canonical_status("PARTIALLY_FILLED"), "partially_filled");
        assert_eq!(canonical_status("STATUS_UNSPECIFIED"), "unspecified");
        // The gateway's spelling is already canonical and survives unchanged.
        assert_eq!(canonical_side("buy"), "buy");
        assert_eq!(canonical_status("partially_filled"), "partially_filled");
    }

    #[test]
    fn canonicalization_never_blanks_a_value_it_does_not_recognize() {
        assert_eq!(canonical_side("99"), "99");
        assert_eq!(canonical_status("99"), "99");
        assert_eq!(canonical_status("something_new"), "something_new");
        assert_eq!(canonical_side(""), "");
    }

    #[test]
    fn a_side_parses_from_either_vocabulary() {
        assert_eq!(OrderSide::from_wire("buy"), Some(OrderSide::Buy));
        assert_eq!(OrderSide::from_wire("sell"), Some(OrderSide::Sell));
        assert_eq!(OrderSide::from_wire("BUY"), Some(OrderSide::Buy));
        assert_eq!(OrderSide::from_wire("SIDE_SELL"), Some(OrderSide::Sell));
        assert_eq!(OrderSide::Buy.as_wire(), SIDE_BUY);
        assert_eq!(OrderSide::Sell.as_wire(), SIDE_SELL);
    }

    #[test]
    fn an_unrecognized_side_is_none_not_a_default() {
        // This is the type-level half of the I7 fix: a caller doing position
        // arithmetic literally cannot obtain an `OrderSide` for a value it
        // does not understand, so it cannot silently score it as zero.
        assert_eq!(OrderSide::from_wire("99"), None);
        assert_eq!(OrderSide::from_wire(""), None);
        assert_eq!(OrderSide::from_wire("unspecified"), None);
        assert_eq!(OrderSide::from_wire("buys"), None);
        // Round-trip through the wire fallback: an unknown proto int becomes
        // a number string, which is still not a side.
        assert_eq!(OrderSide::from_wire(&side_wire(99)), None);
    }

    #[test]
    fn order_update_round_trips_with_money_as_strings() {
        let o = OrderUpdate {
            order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            status: "filled".into(),
            qty: "10".into(),
            filled_qty: "10".into(),
            avg_fill_px: "100.26".into(),
            ts_ns: 7,
        };
        let v = serde_json::to_value(&o).unwrap();
        assert_eq!(v["qty"], "10"); // string, not number
        assert_eq!(v["avg_fill_px"], "100.26");
        assert_eq!(v["ts_ns"], 7); // number
        let back: OrderUpdate = serde_json::from_value(v).unwrap();
        assert_eq!(back, o);
    }

    #[test]
    fn position_update_round_trips() {
        let p = PositionUpdate {
            instrument_id: "BTC-USD.X".into(),
            net_qty: "0.001".into(),
        };
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(v["net_qty"], "0.001");
        let back: PositionUpdate = serde_json::from_value(v).unwrap();
        assert_eq!(back, p);
    }

    #[test]
    fn a_frame_missing_an_optional_money_field_still_parses() {
        // Real frames always carry every field, but a client that fails to
        // parse an order because avg_fill_px was absent would drop the whole
        // row rather than show it — the wrong failure mode for a blotter.
        let o: OrderUpdate =
            serde_json::from_str(r#"{"order_id":"o1","instrument_id":"AAPL.US","ts_ns":1}"#)
                .unwrap();
        assert_eq!(o.order_id, "o1");
        assert_eq!(o.avg_fill_px, "");
        assert_eq!(o.side, "");
    }

    #[test]
    fn a_frame_missing_its_identity_field_is_rejected() {
        // The opposite call: a row with no order_id cannot be keyed, so it is
        // a parse failure, not a blank row.
        assert!(
            serde_json::from_str::<OrderUpdate>(r#"{"instrument_id":"AAPL.US","ts_ns":1}"#)
                .is_err()
        );
        assert!(serde_json::from_str::<PositionUpdate>(r#"{"net_qty":"1"}"#).is_err());
    }
}
