//! Pure conversion of an Alpaca REST order object into a `RECONCILE`-tagged
//! `BrokerOrderUpdate`, mirroring slice A's decoder output field-for-field
//! (same `money_string` / registry / rfc3339 primitives) but sourced from a
//! REST order (a status, not an event) with a `recon:` content-addressed key.

use serde::Deserialize;
use serde_json::value::RawValue;

use contracts::proto::broker::{BrokerOrderUpdate, Source};
use contracts::registry::Registry;
use marketdata::decimal::money_string;
use marketdata::time::rfc3339_to_unix_ns;

const VENUE: &str = "alpaca";

/// The broker-side identity of an order — always parseable regardless of status
/// or `updated_at`. Used by the reconcile sweep to know an order EXISTS at the
/// broker even when it is skipped for emission (unmapped status / no timestamp).
#[derive(Deserialize)]
pub struct OrderRef {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub client_order_id: String,
}

/// Parse just the identity of a raw REST order object; `None` if the JSON is not
/// an object at all (malformed).
pub fn order_ref(raw: &str) -> Option<OrderRef> {
    serde_json::from_str(raw).ok()
}

/// The Alpaca REST order object. Lenient (ignores unknown fields) — vendor JSON
/// is untrusted intermediate data, not our strict strategy spec. Money/qty are
/// captured as `RawValue` so they pass through `money_string`, never f64.
#[derive(Deserialize)]
struct AlpacaOrder {
    #[serde(default)]
    id: String,
    #[serde(default)]
    client_order_id: String,
    #[serde(default)]
    symbol: String,
    #[serde(default)]
    side: Option<String>,
    #[serde(default)]
    order_type: Option<String>,
    #[serde(default, rename = "type")]
    type_field: Option<String>,
    #[serde(default)]
    order_class: Option<String>,
    #[serde(default)]
    qty: Option<Box<RawValue>>,
    #[serde(default)]
    filled_qty: Option<Box<RawValue>>,
    #[serde(default)]
    filled_avg_price: Option<Box<RawValue>>,
    #[serde(default)]
    limit_price: Option<Box<RawValue>>,
    #[serde(default)]
    stop_price: Option<Box<RawValue>>,
    #[serde(default)]
    position_qty: Option<Box<RawValue>>,
    #[serde(default)]
    status: String,
    #[serde(default)]
    updated_at: Option<String>,
}

/// Map an Alpaca REST order `status` onto the event vocabulary B's
/// `status_for_event` consumes. Transient/ambiguous statuses return `None` and
/// are skipped this sweep (they settle into a mapped status later). This is E's
/// only interpretation — projection stays entirely in B.
pub fn rest_status_to_event(status: &str) -> Option<&'static str> {
    match status {
        "pending_new" => Some("pending_new"),
        "new" | "accepted" | "held" => Some("accepted"),
        "replaced" => Some("replaced"),
        "partially_filled" => Some("partial_fill"),
        "filled" => Some("fill"),
        "canceled" => Some("canceled"),
        "rejected" | "suspended" => Some("rejected"),
        "expired" => Some("expired"),
        _ => None,
    }
}

/// Parse a raw REST order object and convert it to a `RECONCILE`
/// `BrokerOrderUpdate`. `Ok(None)` when the status is unmapped; `Err` when the
/// JSON is malformed (caller counts + skips). `raw` is preserved verbatim.
pub fn rest_order_to_update(
    raw: &str,
    registry: &Registry,
    ts_recv_ns: i64,
) -> Result<Option<BrokerOrderUpdate>, serde_json::Error> {
    let order: AlpacaOrder = serde_json::from_str(raw)?;
    Ok(build(&order, raw, registry, ts_recv_ns))
}

fn build(
    order: &AlpacaOrder,
    raw: &str,
    registry: &Registry,
    ts_recv_ns: i64,
) -> Option<BrokerOrderUpdate> {
    let event = rest_status_to_event(&order.status)?;

    let venue_symbol = order.symbol.clone();
    let instrument_id = if venue_symbol.is_empty() {
        String::new()
    } else {
        registry
            .resolve(VENUE, &venue_symbol)
            .map(|id| id.to_string())
            .unwrap_or_default()
    };

    // Content-addressed strictly on the broker's own `updated_at`: an order with
    // no parseable transition timestamp has no stable key, so skip it this sweep
    // (it re-appears with an `updated_at` on its next transition; the live stream
    // carries it meanwhile). Never keyed on poll time.
    let ts_event_ns = rfc3339_to_unix_ns(order.updated_at.as_deref()?).ok()?;

    let order_ref = if !order.client_order_id.is_empty() {
        order.client_order_id.as_str()
    } else if !order.id.is_empty() {
        order.id.as_str()
    } else {
        "unknown"
    };
    let idempotency_key = format!("recon:{order_ref}:{event}:{ts_event_ns}");

    Some(BrokerOrderUpdate {
        event: event.to_string(),
        idempotency_key,
        source: Source::Reconcile as i32,
        broker_order_id: order.id.clone(),
        client_order_id: order.client_order_id.clone(),
        instrument_id,
        venue_symbol,
        side: normalize_token(order.side.as_deref()),
        order_type: normalize_token(order.order_type.as_deref().or(order.type_field.as_deref())),
        order_class: normalize_token(order.order_class.as_deref()),
        qty: money_or_empty(order.qty.as_deref()),
        filled_qty: money_or_empty(order.filled_qty.as_deref()),
        filled_avg_price: money_or_empty(order.filled_avg_price.as_deref()),
        limit_px: money_or_empty(order.limit_price.as_deref()),
        stop_px: money_or_empty(order.stop_price.as_deref()),
        position_qty: money_or_empty(order.position_qty.as_deref()),
        execution_id: String::new(),
        ts_event_ns,
        ts_recv_ns,
        raw: raw.to_string(),
        event_id: String::new(),
        exec_price: String::new(),
        exec_qty: String::new(),
    })
}

/// Canonical decimal string for a raw money/qty scalar, or `""` when absent or
/// unparseable — identical degrade behavior to slice A's decoder.
fn money_or_empty(raw: Option<&RawValue>) -> String {
    raw.and_then(|r| money_string(r).ok()).unwrap_or_default()
}

/// Lower-case an optional enum-ish token, or `""` when absent. No narrowing.
fn normalize_token(value: Option<&str>) -> String {
    value.map(|s| s.to_ascii_lowercase()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::proto::broker::Source;
    use contracts::registry::Registry;

    fn registry() -> Registry {
        Registry::load_default().unwrap()
    }

    #[test]
    fn maps_known_statuses_and_skips_transient() {
        assert_eq!(rest_status_to_event("filled"), Some("fill"));
        assert_eq!(
            rest_status_to_event("partially_filled"),
            Some("partial_fill")
        );
        assert_eq!(rest_status_to_event("new"), Some("accepted"));
        assert_eq!(rest_status_to_event("accepted"), Some("accepted"));
        assert_eq!(rest_status_to_event("canceled"), Some("canceled"));
        assert_eq!(rest_status_to_event("rejected"), Some("rejected"));
        assert_eq!(rest_status_to_event("expired"), Some("expired"));
        assert_eq!(rest_status_to_event("pending_new"), Some("pending_new"));
        assert_eq!(rest_status_to_event("done_for_day"), None);
        assert_eq!(rest_status_to_event("pending_cancel"), None);
    }

    const FILLED_CRYPTO: &str = r#"{
        "id":"b-btc-1","client_order_id":"capy-1","symbol":"BTCUSD",
        "side":"buy","order_type":"market","order_class":"simple",
        "qty":"0.001","filled_qty":"0.001","filled_avg_price":"64000.5",
        "status":"filled","updated_at":"2026-07-15T10:00:00.5Z"
    }"#;

    #[test]
    fn filled_crypto_becomes_reconcile_update_with_content_addressed_key() {
        let u = rest_order_to_update(FILLED_CRYPTO, &registry(), 42)
            .unwrap()
            .expect("mapped status");
        assert_eq!(u.source, Source::Reconcile as i32);
        assert_eq!(u.event, "fill");
        assert_eq!(u.instrument_id, "BTC-USD.X"); // slashless resolves via registry
        assert_eq!(u.venue_symbol, "BTCUSD");
        assert_eq!(u.filled_qty, "0.001");
        assert_eq!(u.filled_avg_price, "64000.5");
        // key = recon:<client_order_id>:<event>:<updated_at_ns>, not poll time
        let updated_ns = marketdata::time::rfc3339_to_unix_ns("2026-07-15T10:00:00.5Z").unwrap();
        assert_eq!(u.idempotency_key, format!("recon:capy-1:fill:{updated_ns}"));
        assert_eq!(u.ts_event_ns, updated_ns);
    }

    #[test]
    fn re_converting_the_same_order_yields_an_identical_key() {
        let a = rest_order_to_update(FILLED_CRYPTO, &registry(), 1)
            .unwrap()
            .unwrap();
        let b = rest_order_to_update(FILLED_CRYPTO, &registry(), 999)
            .unwrap()
            .unwrap();
        assert_eq!(a.idempotency_key, b.idempotency_key); // ts_recv differs, key stable
    }

    #[test]
    fn unmapped_status_is_skipped() {
        let raw = r#"{"id":"x","client_order_id":"c","symbol":"AAPL","status":"done_for_day","updated_at":"2026-07-15T10:00:00Z"}"#;
        assert!(rest_order_to_update(raw, &registry(), 1).unwrap().is_none());
    }

    #[test]
    fn unknown_symbol_yields_empty_instrument_but_preserves_venue_symbol() {
        let raw = r#"{"id":"x","client_order_id":"c","symbol":"ZZZZ","status":"filled","updated_at":"2026-07-15T10:00:00Z"}"#;
        let u = rest_order_to_update(raw, &registry(), 1).unwrap().unwrap();
        assert_eq!(u.instrument_id, "");
        assert_eq!(u.venue_symbol, "ZZZZ");
    }

    #[test]
    fn absent_money_fields_degrade_to_empty() {
        let raw = r#"{"id":"x","client_order_id":"c","symbol":"AAPL","status":"accepted","updated_at":"2026-07-15T10:00:00Z"}"#;
        let u = rest_order_to_update(raw, &registry(), 1).unwrap().unwrap();
        assert_eq!(u.filled_qty, "");
        assert_eq!(u.limit_px, "");
    }

    #[test]
    fn falls_back_to_broker_id_when_client_order_id_absent() {
        let raw = r#"{"id":"b-9","client_order_id":"","symbol":"AAPL","status":"filled","updated_at":"2026-07-15T10:00:00Z"}"#;
        let u = rest_order_to_update(raw, &registry(), 1).unwrap().unwrap();
        assert!(u.idempotency_key.starts_with("recon:b-9:fill:"));
    }

    #[test]
    fn malformed_json_is_an_error() {
        assert!(rest_order_to_update("{not json", &registry(), 1).is_err());
    }

    #[test]
    fn missing_updated_at_is_skipped() {
        let raw = r#"{"id":"x","client_order_id":"c","symbol":"AAPL","status":"filled"}"#;
        assert!(rest_order_to_update(raw, &registry(), 123)
            .unwrap()
            .is_none());
    }

    #[test]
    fn unparseable_updated_at_is_skipped() {
        // updated_at present but not RFC3339 -> no stable content-addressed key -> skip.
        let raw = r#"{"id":"x","client_order_id":"c","symbol":"AAPL","status":"filled","updated_at":"not-a-timestamp"}"#;
        assert!(rest_order_to_update(raw, &registry(), 1).unwrap().is_none());
    }

    #[test]
    fn order_ref_extracts_identity_even_when_update_is_skipped() {
        // done_for_day is unmapped AND there is no updated_at -> rest_order_to_update skips it,
        // but the order still EXISTS at the broker, so its identity must be extractable.
        let raw = r#"{"id":"b-77","client_order_id":"capy-live","symbol":"AAPL","status":"done_for_day"}"#;
        assert!(rest_order_to_update(raw, &registry(), 1).unwrap().is_none());
        let r = order_ref(raw).unwrap();
        assert_eq!(r.id, "b-77");
        assert_eq!(r.client_order_id, "capy-live");
    }
}
