//! Pure mapping from a validated `OrderRequest` to the Alpaca order request.
//! Asset-class rules live here: crypto submits the slashed venue symbol and is
//! forced to GTC (DAY is rejected for crypto — LESSONS). No I/O.
//!
//! Produces `alpaca_rs_client::trading::requests::OrderRequest` rather than a
//! hand-built `serde_json::Value`. The wire shape is unchanged — the tests
//! below assert the serialized body field by field — but the enums now do work
//! a string map could not: an unroutable side/type/TIF is a typed error here
//! instead of a 422 from the broker.

use alpaca_rs_client::trading::enums::{OrderClass, OrderSide, OrderType, TimeInForce};
use alpaca_rs_client::trading::requests::{
    OrderRequest as AlpacaOrder, StopLoss as AlpacaStopLoss, TakeProfit as AlpacaTakeProfit,
};
use contracts::registry::{AssetClass, Registry};
use rust_decimal::Decimal;
use std::str::FromStr;
use thiserror::Error;

use crate::risk::request::OrderRequest;

#[derive(Debug, Error)]
pub enum MapError {
    #[error("unknown instrument_id {0:?}")]
    UnknownInstrument(String),
    /// A value that reached here unroutable. `risk::validate` runs first, so
    /// this is a programming error rather than operator input — but it is a
    /// typed refusal at the boundary instead of a 422 from the broker.
    #[error("unsupported {field} {value:?}")]
    Unsupported { field: &'static str, value: String },
    #[error("malformed decimal for {field}: {value:?}")]
    BadDecimal { field: &'static str, value: String },
}

fn side_of(s: &str) -> Result<OrderSide, MapError> {
    match s {
        "buy" => Ok(OrderSide::Buy),
        "sell" => Ok(OrderSide::Sell),
        "sell_short" => Ok(OrderSide::SellShort),
        other => Err(MapError::Unsupported {
            field: "side",
            value: other.to_string(),
        }),
    }
}

fn type_of(s: &str) -> Result<OrderType, MapError> {
    match s {
        "market" => Ok(OrderType::Market),
        "limit" => Ok(OrderType::Limit),
        "stop" => Ok(OrderType::Stop),
        "stop_limit" => Ok(OrderType::StopLimit),
        "trailing_stop" => Ok(OrderType::TrailingStop),
        other => Err(MapError::Unsupported {
            field: "type",
            value: other.to_string(),
        }),
    }
}

fn tif_of(s: &str) -> Result<TimeInForce, MapError> {
    match s {
        "day" => Ok(TimeInForce::Day),
        "gtc" => Ok(TimeInForce::Gtc),
        "opg" => Ok(TimeInForce::Opg),
        "cls" => Ok(TimeInForce::Cls),
        "ioc" => Ok(TimeInForce::Ioc),
        "fok" => Ok(TimeInForce::Fok),
        other => Err(MapError::Unsupported {
            field: "time_in_force",
            value: other.to_string(),
        }),
    }
}

fn class_of(s: &str) -> Result<OrderClass, MapError> {
    match s {
        "simple" => Ok(OrderClass::Simple),
        "bracket" => Ok(OrderClass::Bracket),
        "oco" => Ok(OrderClass::Oco),
        "oto" => Ok(OrderClass::Oto),
        "mleg" => Ok(OrderClass::Mleg),
        other => Err(MapError::Unsupported {
            field: "order_class",
            value: other.to_string(),
        }),
    }
}

/// Money and size arrive as decimal STRINGS and stay exact — parsed straight to
/// `Decimal`, never through an intermediate float (principle 4).
fn dec(field: &'static str, v: &str) -> Result<Decimal, MapError> {
    Decimal::from_str(v).map_err(|_| MapError::BadDecimal {
        field,
        value: v.to_string(),
    })
}

/// A fresh client order id. `capy-` prefix marks ours in the broker stream.
pub fn new_client_order_id() -> String {
    format!("capy-{}", uuid::Uuid::new_v4())
}

/// Build the Alpaca order request. Assumes `req` already passed risk validation.
pub fn build_alpaca_order(
    req: &OrderRequest,
    registry: &Registry,
) -> Result<AlpacaOrder, MapError> {
    let inst = registry
        .instrument(&req.instrument_id)
        .ok_or_else(|| MapError::UnknownInstrument(req.instrument_id.clone()))?;
    let alpaca_symbol = inst
        .venues
        .get("alpaca")
        .map(|v| v.symbol.clone())
        .ok_or_else(|| MapError::UnknownInstrument(req.instrument_id.clone()))?;

    // Crypto is always GTC regardless of what the caller asked for.
    let tif = if inst.asset_class == AssetClass::Crypto {
        "gtc"
    } else {
        req.time_in_force.as_str()
    };

    // Written as a full struct literal on purpose: if the library gains a
    // field, this stops compiling instead of silently sending a default.
    let mut order = AlpacaOrder {
        symbol: alpaca_symbol,
        side: side_of(&req.side)?,
        order_type: type_of(&req.order_type)?,
        time_in_force: tif_of(tif)?,
        qty: None,
        notional: None,
        limit_price: None,
        stop_price: None,
        trail_percent: None,
        trail_price: None,
        extended_hours: None,
        client_order_id: None,
        order_class: None,
        take_profit: None,
        stop_loss: None,
        position_intent: None,
        legs: None,
    };

    if let Some(q) = &req.qty {
        order.qty = Some(dec("qty", q)?);
    }
    if let Some(n) = &req.notional {
        order.notional = Some(dec("notional", n)?);
    }
    if let Some(lp) = &req.limit_price {
        order.limit_price = Some(dec("limit_price", lp)?);
    }
    if let Some(sp) = &req.stop_price {
        order.stop_price = Some(dec("stop_price", sp)?);
    }
    // Equities only, and only when asked for. Crypto never carries it: it
    // trades 24/7, so there is no session to extend and the flag would read as
    // though it did something. `risk::validate` has already refused the
    // combinations Alpaca rejects (non-limit, or a TIF outside day/gtc).
    if req.extended_hours && inst.asset_class != AssetClass::Crypto {
        order.extended_hours = Some(true);
    }
    if !req.order_class.is_empty() {
        order.order_class = Some(class_of(&req.order_class)?);
    }
    if let Some(tp) = &req.take_profit {
        order.take_profit = Some(AlpacaTakeProfit {
            limit_price: dec("take_profit.limit_price", &tp.limit_price)?,
        });
    }
    if let Some(sl) = &req.stop_loss {
        order.stop_loss = Some(AlpacaStopLoss {
            stop_price: dec("stop_loss.stop_price", &sl.stop_price)?,
            limit_price: match &sl.limit_price {
                Some(lp) => Some(dec("stop_loss.limit_price", lp)?),
                None => None,
            },
        });
    }
    Ok(order)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::risk::request::OrderRequest;
    use contracts::registry::Registry;

    fn reg() -> Registry {
        Registry::load_default().unwrap()
    }

    fn crypto_market() -> OrderRequest {
        OrderRequest {
            instrument_id: "BTC-USD.X".into(),
            side: "buy".into(),
            order_type: "market".into(),
            notional: Some("100".into()),
            time_in_force: "gtc".into(),
            ..Default::default()
        }
    }

    #[test]
    fn crypto_uses_slashed_symbol_and_forces_gtc() {
        let mut req = crypto_market();
        req.time_in_force = "day".into(); // caller lied; crypto must be gtc
        let body = build_alpaca_order(&req, &reg()).unwrap();
        // Assert the WIRE body: what the broker actually receives. Indexing the
        // struct instead would stop testing serialization, which is the half
        // that can silently change under a dependency bump.
        let body = serde_json::to_value(&body).expect("order serializes");
        assert_eq!(body["symbol"], "BTC/USD");
        assert_eq!(body["time_in_force"], "gtc");
        assert_eq!(body["notional"], "100");
        assert_eq!(body["side"], "buy");
        assert_eq!(body["type"], "market");
    }

    #[test]
    fn equity_keeps_symbol_and_tif_and_maps_limit() {
        let req = OrderRequest {
            instrument_id: "AAPL.US".into(),
            side: "sell".into(),
            order_type: "limit".into(),
            qty: Some("5".into()),
            limit_price: Some("190.25".into()),
            time_in_force: "day".into(),
            ..Default::default()
        };
        let body = build_alpaca_order(&req, &reg()).unwrap();
        // Assert the WIRE body: what the broker actually receives. Indexing the
        // struct instead would stop testing serialization, which is the half
        // that can silently change under a dependency bump.
        let body = serde_json::to_value(&body).expect("order serializes");
        assert_eq!(body["symbol"], "AAPL");
        assert_eq!(body["time_in_force"], "day");
        assert_eq!(body["qty"], "5");
        assert_eq!(body["limit_price"], "190.25");
        assert_eq!(body["type"], "limit");
    }

    /// R-BL9: `protective_stop_px` is METADATA and must never reach the broker.
    ///
    /// It records the level core-api will place as a SEPARATE `stop_limit`
    /// after the fill, for the crypto case where Alpaca refuses an attached
    /// bracket entirely. Forwarding it would either be ignored or promote the
    /// entry to an advanced order class the broker rejects — the exact failure
    /// R-BL8 spent a whole verification run diagnosing.
    #[test]
    fn protective_stop_px_never_reaches_the_broker_body() {
        let mut req = OrderRequest {
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            order_type: "market".into(),
            qty: Some("1".into()),
            time_in_force: "day".into(),
            ..Default::default()
        };
        req.protective_stop_px = Some("150".into());

        let body = build_alpaca_order(&req, &reg()).unwrap();
        // Assert the WIRE body: what the broker actually receives. Indexing the
        // struct instead would stop testing serialization, which is the half
        // that can silently change under a dependency bump.
        let body = serde_json::to_value(&body).expect("order serializes");

        assert!(
            body.get("protective_stop_px").is_none(),
            "metadata must not be forwarded to the broker"
        );
        assert!(
            body.get("stop_loss").is_none(),
            "it must not become a bracket leg either -- crypto refuses those"
        );
        assert!(
            body.get("order_class").is_none(),
            "and it must not promote the entry to an advanced order class"
        );
    }

    #[test]
    fn bracket_class_emits_take_profit_and_stop_loss_legs() {
        let mut req = OrderRequest {
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            order_type: "market".into(),
            qty: Some("1".into()),
            order_class: "bracket".into(),
            time_in_force: "day".into(),
            ..Default::default()
        };
        req.take_profit = Some(crate::risk::request::TakeProfit {
            limit_price: "200".into(),
        });
        req.stop_loss = Some(crate::risk::request::StopLoss {
            stop_price: "150".into(),
            limit_price: None,
        });
        let body = build_alpaca_order(&req, &reg()).unwrap();
        // Assert the WIRE body: what the broker actually receives. Indexing the
        // struct instead would stop testing serialization, which is the half
        // that can silently change under a dependency bump.
        let body = serde_json::to_value(&body).expect("order serializes");
        assert_eq!(body["order_class"], "bracket");
        assert_eq!(body["take_profit"]["limit_price"], "200");
        assert_eq!(body["stop_loss"]["stop_price"], "150");
        assert!(
            body["stop_loss"].get("limit_price").is_none()
                || body["stop_loss"]["limit_price"].is_null()
        );
    }

    #[test]
    fn unknown_instrument_is_an_error() {
        let mut req = crypto_market();
        req.instrument_id = "NOPE".into();
        assert!(matches!(
            build_alpaca_order(&req, &reg()),
            Err(MapError::UnknownInstrument(_))
        ));
    }

    #[test]
    fn an_unregistered_equity_maps_to_its_bare_symbol() {
        // The emergency close of an unregistered equity (flatten, panic) goes
        // through this builder; it must find the symbol (DECISIONS 20).
        let mut req = crypto_market();
        req.instrument_id = "F.US".into();
        req.time_in_force = "day".into();
        let order = build_alpaca_order(&req, &reg()).unwrap();
        assert_eq!(order.symbol, "F");
    }

    #[test]
    fn new_client_order_id_is_prefixed_and_unique() {
        let a = new_client_order_id();
        let b = new_client_order_id();
        assert!(a.starts_with("capy-"));
        assert_ne!(a, b);
    }

    #[test]
    fn extended_hours_is_absent_unless_requested() {
        let req = OrderRequest {
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            order_type: "limit".into(),
            limit_price: Some("90".into()),
            qty: Some("1".into()),
            time_in_force: "day".into(),
            ..Default::default()
        };
        let body = build_alpaca_order(&req, &Registry::load_default().unwrap()).unwrap();
        // Assert the WIRE body: what the broker actually receives. Indexing the
        // struct instead would stop testing serialization, which is the half
        // that can silently change under a dependency bump.
        let body = serde_json::to_value(&body).expect("order serializes");
        assert!(
            body.get("extended_hours").is_none(),
            "the field must not appear at all on an ordinary order"
        );
    }

    #[test]
    fn a_requested_equity_order_carries_extended_hours() {
        let req = OrderRequest {
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            order_type: "limit".into(),
            limit_price: Some("90".into()),
            qty: Some("1".into()),
            time_in_force: "day".into(),
            extended_hours: true,
            ..Default::default()
        };
        let body = build_alpaca_order(&req, &Registry::load_default().unwrap()).unwrap();
        // Assert the WIRE body: what the broker actually receives. Indexing the
        // struct instead would stop testing serialization, which is the half
        // that can silently change under a dependency bump.
        let body = serde_json::to_value(&body).expect("order serializes");
        assert_eq!(body["extended_hours"], true);
    }

    /// Crypto has no session to extend. `risk::validate` rejects this before
    /// it reaches the mapper; pinned here too because the mapper is the last
    /// thing between us and the broker.
    #[test]
    fn crypto_never_carries_extended_hours() {
        let req = OrderRequest {
            instrument_id: "BTC-USD.X".into(),
            side: "buy".into(),
            order_type: "limit".into(),
            limit_price: Some("1000".into()),
            qty: Some("0.001".into()),
            time_in_force: "gtc".into(),
            extended_hours: true,
            ..Default::default()
        };
        let body = build_alpaca_order(&req, &Registry::load_default().unwrap()).unwrap();
        // Assert the WIRE body: what the broker actually receives. Indexing the
        // struct instead would stop testing serialization, which is the half
        // that can silently change under a dependency bump.
        let body = serde_json::to_value(&body).expect("order serializes");
        assert!(body.get("extended_hours").is_none());
    }
}
