//! The `POST /orders` request body, mirroring core-api's
//! `risk::request::OrderRequest` (`services/core-api/src/risk/request.rs:27-82`)
//! field-for-field.
//!
//! **No `Default`.** The server's copy derives it because the server builds
//! partial requests internally (`close_position` uses `..Default::default()`).
//! A defaulted order request on the client is never meaningful — empty
//! instrument, empty side, no size — so it is not offered. The editable
//! starting point is [`crate::order::ticket::OrderDraft::blank`], a different
//! type with a different job.
//!
//! **Absent means omitted, never `null`.** Every optional field carries
//! `skip_serializing_if = "Option::is_none"`, and `order_class` is skipped when
//! empty. The load-bearing case is [`StopLoss::limit_price`]: core-api's
//! `submit::order::build_alpaca_order` (lines 66-72) omits that key rather than
//! sending `null` when the leg is a plain stop, because a `null` there once
//! crashed every plain-stop bracket (docs/legacy/LESSONS.md §2, f60e356).
//!
//! **Money is never a float** (CLAUDE.md principle #4): every price and size
//! below is a decimal string, carrying the operator's own digits verbatim.
//! Nothing in the ticket's display path — rounding, formatting, the `Decimal`
//! geometry recompute — ever writes back into these fields.
//!
//! Deliberately absent: `strategy_id` (bot-runtime attribution; a manual
//! ticket omits it and the server defaults it to `None`), and
//! `is_bracket_child` / `is_emergency`, which are `skip_deserializing`
//! server-side and can never be set from a wire body at all.

use serde::{Deserialize, Serialize};

/// A bracket take-profit leg: a `limit` order at the profit target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TakeProfit {
    pub limit_price: String,
}

/// A bracket stop-loss leg. `limit_price` is **optional**, and `None` is a
/// valid plain-stop leg that must serialize as an *absent key* — see the
/// module doc.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopLoss {
    pub stop_price: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_price: Option<String>,
}

/// A proposed order. Exactly one of `qty` / `notional` is set — the server
/// rejects both and neither with `BadSize` (`risk/validate.rs:104-117`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderRequest {
    pub instrument_id: String,
    /// `"buy"` or `"sell"`.
    pub side: String,
    /// `"market"`, `"limit"`, `"stop"`, or `"stop_limit"`.
    pub order_type: String,
    /// `""` (simple) or `"bracket"`. The ticket does not offer `oto`, `oco`,
    /// or `otoco` — see the plan's settled decision 8.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub order_class: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qty: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notional: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_price: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_price: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub take_profit: Option<TakeProfit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_loss: Option<StopLoss>,
    /// The **derived** time in force, not the operator's raw choice (spec
    /// finding I4). `submit::order::build_alpaca_order` coerces crypto to
    /// `"gtc"` on the way to Alpaca but stores the pre-mapping value in
    /// `order_submissions.request`, so sending the derived value is what makes
    /// the audit echo match what the broker was actually told. See
    /// [`crate::order::ticket::derive_time_in_force`].
    pub time_in_force: String,
    /// Pre-market / after-hours eligibility. Omitted entirely when false, so
    /// an ordinary order's body is byte-identical to what it was before this
    /// existed, and core-api's `#[serde(default)]` reads the absence as false.
    #[serde(default, skip_serializing_if = "is_false")]
    pub extended_hours: bool,
    /// The client-minted idempotency key. A plain `String`, not an `Option`:
    /// this client always supplies one. (The server's field is optional
    /// because `close_position` and the admin flatten path pass `None`.)
    pub client_order_id: String,
    /// The trade idea this order was loaded from (PLAN B9 / core-api B8), if
    /// any. Metadata only: core-api records it and marks the idea submitted,
    /// and it never changes risk or what the broker is sent. Omitted when
    /// absent, so an ordinary order's body is unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idea_id: Option<String>,
    /// R-BL9 post-fill protective stop level. Metadata to core-api: it never
    /// reaches the broker body; core-api places a broker-held stop at this
    /// level once the entry fills. Omitted, never `null`, when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protective_stop_px: Option<String>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[cfg(test)]
mod tests {
    use super::*;

    fn market_buy() -> OrderRequest {
        OrderRequest {
            extended_hours: false,
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            order_type: "market".into(),
            order_class: String::new(),
            qty: Some("10".into()),
            notional: None,
            limit_price: None,
            stop_price: None,
            take_profit: None,
            stop_loss: None,
            time_in_force: "day".into(),
            client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
            idea_id: None,
            protective_stop_px: None,
        }
    }

    #[test]
    fn a_simple_request_omits_every_absent_field_rather_than_sending_null() {
        let v = serde_json::to_value(market_buy()).unwrap();
        let obj = v.as_object().expect("an object");
        for absent in [
            "notional",
            "limit_price",
            "stop_price",
            "take_profit",
            "stop_loss",
            "order_class",
        ] {
            assert!(
                !obj.contains_key(absent),
                "{absent} must be omitted, not null: {v}"
            );
        }
        assert_eq!(obj.len(), 6, "exactly the six present fields: {v}");
    }

    #[test]
    fn money_and_size_are_strings_on_the_wire() {
        // CLAUDE.md principle #4. A JSON number here would be a float in
        // every consumer that parses it loosely.
        let v = serde_json::to_value(market_buy()).unwrap();
        assert_eq!(v["qty"], "10");
        assert!(v["qty"].is_string());
        assert_eq!(v["instrument_id"], "AAPL.US");
        assert_eq!(v["side"], "buy");
        assert_eq!(v["order_type"], "market");
        assert_eq!(v["time_in_force"], "day");
        assert_eq!(
            v["client_order_id"],
            "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427"
        );
    }

    #[test]
    fn a_plain_stop_bracket_leg_omits_limit_price_it_never_sends_null() {
        // LESSONS f60e356: a null limit_price on the stop leg once crashed
        // every plain-stop bracket. core-api's build_alpaca_order omits the
        // key (submit/order.rs:66-72); this mirror must too, or the plain
        // stop stops being a plain stop the moment it reaches the broker.
        let mut req = market_buy();
        req.order_class = "bracket".into();
        req.take_profit = Some(TakeProfit {
            limit_price: "110".into(),
        });
        req.stop_loss = Some(StopLoss {
            stop_price: "95".into(),
            limit_price: None,
        });

        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(v["order_class"], "bracket");
        assert_eq!(v["take_profit"]["limit_price"], "110");
        assert_eq!(v["stop_loss"]["stop_price"], "95");
        let leg = v["stop_loss"].as_object().expect("stop_loss object");
        assert!(
            !leg.contains_key("limit_price"),
            "plain stop must omit limit_price entirely: {v}"
        );
        assert_eq!(leg.len(), 1);
    }

    #[test]
    fn a_stop_limit_bracket_leg_does_carry_its_limit_price() {
        // The other half: when the operator DID ask for a stop-limit exit,
        // the key must be present. Omitting it would silently downgrade the
        // exit to a plain stop.
        let mut req = market_buy();
        req.order_class = "bracket".into();
        req.take_profit = Some(TakeProfit {
            limit_price: "110".into(),
        });
        req.stop_loss = Some(StopLoss {
            stop_price: "95".into(),
            limit_price: Some("94.50".into()),
        });

        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(v["stop_loss"]["limit_price"], "94.50");
    }

    #[test]
    fn a_notional_order_carries_notional_and_omits_qty() {
        let mut req = market_buy();
        req.qty = None;
        req.notional = Some("500".into());
        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(v["notional"], "500");
        assert!(!v.as_object().unwrap().contains_key("qty"));
    }

    #[test]
    fn a_request_round_trips() {
        // The server function passes this type across the wire in BOTH
        // directions (browser -> web-ui server fn -> core-api), so it must
        // deserialize into exactly what was serialized.
        let mut req = market_buy();
        req.order_type = "stop_limit".into();
        req.limit_price = Some("101.25".into());
        req.stop_price = Some("101".into());
        let json = serde_json::to_string(&req).unwrap();
        let back: OrderRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back, req);
    }
}
