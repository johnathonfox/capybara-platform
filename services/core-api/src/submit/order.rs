//! Pure mapping from a validated `OrderRequest` to the Alpaca `POST /v2/orders`
//! JSON body. Asset-class rules live here: crypto submits the slashed venue
//! symbol and is forced to GTC (DAY is rejected for crypto — LESSONS). No I/O.

use contracts::registry::{AssetClass, Registry};
use serde_json::{json, Map, Value};
use thiserror::Error;

use crate::risk::request::OrderRequest;

#[derive(Debug, Error)]
pub enum MapError {
    #[error("unknown instrument_id {0:?}")]
    UnknownInstrument(String),
}

/// A fresh client order id. `capy-` prefix marks ours in the broker stream.
pub fn new_client_order_id() -> String {
    format!("capy-{}", uuid::Uuid::new_v4())
}

/// Build the Alpaca order body. Assumes `req` already passed risk validation.
pub fn build_alpaca_order(req: &OrderRequest, registry: &Registry) -> Result<Value, MapError> {
    let inst = registry
        .get(&req.instrument_id)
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

    let mut body = Map::new();
    body.insert("symbol".into(), json!(alpaca_symbol));
    body.insert("side".into(), json!(req.side));
    body.insert("type".into(), json!(req.order_type));
    body.insert("time_in_force".into(), json!(tif));
    if let Some(q) = &req.qty {
        body.insert("qty".into(), json!(q));
    }
    if let Some(n) = &req.notional {
        body.insert("notional".into(), json!(n));
    }
    if let Some(lp) = &req.limit_price {
        body.insert("limit_price".into(), json!(lp));
    }
    if let Some(sp) = &req.stop_price {
        body.insert("stop_price".into(), json!(sp));
    }
    // Equities only, and only when asked for. Crypto never carries it: it
    // trades 24/7, so there is no session to extend and the flag would read as
    // though it did something. `risk::validate` has already refused the
    // combinations Alpaca rejects (non-limit, or a TIF outside day/gtc).
    if req.extended_hours && inst.asset_class != AssetClass::Crypto {
        body.insert("extended_hours".into(), json!(true));
    }
    if !req.order_class.is_empty() {
        body.insert("order_class".into(), json!(req.order_class));
    }
    if let Some(tp) = &req.take_profit {
        body.insert(
            "take_profit".into(),
            json!({ "limit_price": tp.limit_price }),
        );
    }
    if let Some(sl) = &req.stop_loss {
        let mut leg = Map::new();
        leg.insert("stop_price".into(), json!(sl.stop_price));
        if let Some(lp) = &sl.limit_price {
            leg.insert("limit_price".into(), json!(lp));
        }
        body.insert("stop_loss".into(), Value::Object(leg));
    }
    Ok(Value::Object(body))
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
        req.instrument_id = "NOPE.US".into();
        assert!(matches!(
            build_alpaca_order(&req, &reg()),
            Err(MapError::UnknownInstrument(_))
        ));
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
        assert!(body.get("extended_hours").is_none());
    }
}
