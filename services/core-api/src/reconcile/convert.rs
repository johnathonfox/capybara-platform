//! Pure conversion of an Alpaca REST order object into a `RECONCILE`-tagged
//! `BrokerOrderUpdate`, mirroring slice A's decoder output field-for-field
//! (same `money_string` / registry / rfc3339 primitives) but sourced from a
//! REST order (a status, not an event) with a `recon:` content-addressed key.

use alpaca_rs_client::trading::models::Order as SdkOrder;
use rust_decimal::Decimal;
use serde::Deserialize;

use contracts::proto::broker::{BrokerOrderUpdate, Source};
use contracts::registry::Registry;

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
    let order: SdkOrder = serde_json::from_str(raw)?;
    Ok(build(&order, raw, registry, ts_recv_ns))
}

fn build(
    order: &SdkOrder,
    raw: &str,
    registry: &Registry,
    ts_recv_ns: i64,
) -> Option<BrokerOrderUpdate> {
    // The SDK types `status` as an enum; the event map is keyed on Alpaca's
    // wire token, so round-trip through the same serde rename rather than
    // re-deriving the spelling here.
    let status = wire_token(&order.status);
    let event = rest_status_to_event(&status)?;

    let venue_symbol = order.symbol.clone();
    let instrument_id = if venue_symbol.is_empty() {
        String::new()
    } else {
        // The order's own asset class decides whether an unregistered
        // symbol is a synthetic equity (DECISIONS 20) or stays unresolved.
        let asset_class = wire_token(&order.asset_class);
        registry
            .resolve_broker(VENUE, &venue_symbol, Some(asset_class.as_str()))
            .map(|id| id.into_owned())
            .unwrap_or_default()
    };

    // Content-addressed strictly on the broker's own `updated_at`: an order with
    // no parseable transition timestamp has no stable key, so skip it this sweep
    // (it re-appears with an `updated_at` on its next transition; the live stream
    // carries it meanwhile). Never keyed on poll time.
    let ts_event_ns = order.updated_at?.timestamp_nanos_opt()?;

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
        side: wire_token(&order.side),
        // The SDK reads both the legacy `type` key and `order_type`, so the
        // two-field fallback this used to need is gone.
        order_type: wire_token(&order.order_type),
        order_class: order
            .order_class
            .as_ref()
            .map(wire_token)
            .unwrap_or_default(),
        qty: money(order.qty),
        filled_qty: money(order.filled_qty),
        filled_avg_price: money(order.filled_avg_price),
        limit_px: money(order.limit_price),
        stop_px: money(order.stop_price),
        // REST orders carry no `position_qty` — it is a trade-updates field —
        // so this was always empty on this path. The stream decoder
        // (`marketdata::broker_orders`) is where it is populated.
        position_qty: String::new(),
        execution_id: String::new(),
        ts_event_ns,
        ts_recv_ns,
        raw: raw.to_string(),
        event_id: String::new(),
        exec_price: String::new(),
        exec_qty: String::new(),
    })
}

/// Canonical decimal string, or `""` when absent — the same degrade behaviour
/// the `RawValue` version had. The SDK already parsed these to `Decimal`
/// without touching f64, so this is a formatting step, not a parse.
fn money(v: Option<Decimal>) -> String {
    v.map(|d| d.to_string()).unwrap_or_default()
}

/// An SDK enum's Alpaca wire token, lower-cased. Serializing through serde is
/// what keeps this in step with the vendor spelling: hand-writing a match here
/// would silently drift the moment the SDK renames a variant.
fn wire_token<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|x| x.as_str().map(|s| s.to_ascii_lowercase()))
        .unwrap_or_default()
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
        "asset_id":"276e2673-764b-4ab6-a611-caf665ca6340","asset_class":"crypto",
        "time_in_force":"gtc","extended_hours":false,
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
        let raw = r#"{"id":"x","asset_id":"b0b6dd9d-8b9b-48a9-ba46-b9d54906e415","asset_class":"us_equity","time_in_force":"day","extended_hours":false,"side":"buy","order_type":"market","client_order_id":"c","symbol":"AAPL","status":"done_for_day","updated_at":"2026-07-15T10:00:00Z"}"#;
        assert!(rest_order_to_update(raw, &registry(), 1).unwrap().is_none());
    }

    #[test]
    fn unregistered_us_equity_resolves_to_its_synthetic_id() {
        // Before A2 this produced "" and the fill had no ledger key.
        let raw = r#"{"id":"x","asset_id":"b0b6dd9d-8b9b-48a9-ba46-b9d54906e415","asset_class":"us_equity","time_in_force":"day","extended_hours":false,"side":"buy","order_type":"market","client_order_id":"c","symbol":"ZZZZ","status":"filled","updated_at":"2026-07-15T10:00:00Z"}"#;
        let u = rest_order_to_update(raw, &registry(), 1).unwrap().unwrap();
        assert_eq!(u.instrument_id, "ZZZZ.US");
        assert_eq!(u.venue_symbol, "ZZZZ");
    }

    #[test]
    fn unknown_crypto_symbol_yields_empty_instrument_but_preserves_venue_symbol() {
        let raw = r#"{"id":"x","asset_id":"b0b6dd9d-8b9b-48a9-ba46-b9d54906e415","asset_class":"crypto","time_in_force":"gtc","extended_hours":false,"side":"buy","order_type":"market","client_order_id":"c","symbol":"WOOFUSD","status":"filled","updated_at":"2026-07-15T10:00:00Z"}"#;
        let u = rest_order_to_update(raw, &registry(), 1).unwrap().unwrap();
        assert_eq!(u.instrument_id, "");
        assert_eq!(u.venue_symbol, "WOOFUSD");
    }

    #[test]
    fn absent_money_fields_degrade_to_empty() {
        let raw = r#"{"id":"x","asset_id":"b0b6dd9d-8b9b-48a9-ba46-b9d54906e415","asset_class":"us_equity","time_in_force":"day","extended_hours":false,"side":"buy","order_type":"market","client_order_id":"c","symbol":"AAPL","status":"accepted","updated_at":"2026-07-15T10:00:00Z"}"#;
        let u = rest_order_to_update(raw, &registry(), 1).unwrap().unwrap();
        assert_eq!(u.filled_qty, "");
        assert_eq!(u.limit_px, "");
    }

    #[test]
    fn falls_back_to_broker_id_when_client_order_id_absent() {
        let raw = r#"{"id":"b-9","asset_id":"b0b6dd9d-8b9b-48a9-ba46-b9d54906e415","asset_class":"us_equity","time_in_force":"day","extended_hours":false,"side":"buy","order_type":"market","client_order_id":"","symbol":"AAPL","status":"filled","updated_at":"2026-07-15T10:00:00Z"}"#;
        let u = rest_order_to_update(raw, &registry(), 1).unwrap().unwrap();
        assert!(u.idempotency_key.starts_with("recon:b-9:fill:"));
    }

    #[test]
    fn malformed_json_is_an_error() {
        assert!(rest_order_to_update("{not json", &registry(), 1).is_err());
    }

    #[test]
    fn missing_updated_at_is_skipped() {
        let raw = r#"{"id":"x","asset_id":"b0b6dd9d-8b9b-48a9-ba46-b9d54906e415","asset_class":"us_equity","time_in_force":"day","extended_hours":false,"side":"buy","order_type":"market","client_order_id":"c","symbol":"AAPL","status":"filled"}"#;
        assert!(rest_order_to_update(raw, &registry(), 123)
            .unwrap()
            .is_none());
    }

    #[test]
    fn an_unparseable_updated_at_is_refused_not_emitted() {
        // BEHAVIOUR CHANGE, recorded deliberately. The hand-rolled struct took
        // `updated_at` as a String and returned `Ok(None)` — a silent skip — on
        // a timestamp it could not parse. The SDK types it as `DateTime<Utc>`,
        // so a malformed value now fails the whole order parse and surfaces as
        // `Err`.
        //
        // The OUTCOME is the same where it matters: no update is emitted, and
        // `order_ref` still recovers the order's identity from the same bytes,
        // so the sweep still knows the order exists at the broker. What changed
        // is that the sweep now COUNTS it as malformed instead of dropping it
        // silently, which is the louder of the two.
        let raw = r#"{"id":"x","asset_id":"b0b6dd9d-8b9b-48a9-ba46-b9d54906e415","asset_class":"us_equity","time_in_force":"day","extended_hours":false,"side":"buy","order_type":"market","client_order_id":"c","symbol":"AAPL","status":"filled","updated_at":"not-a-timestamp"}"#;
        assert!(rest_order_to_update(raw, &registry(), 1).is_err());
        assert_eq!(
            order_ref(raw).expect("identity is still recoverable").id,
            "x"
        );
    }

    #[test]
    fn order_ref_extracts_identity_even_when_update_is_skipped() {
        // done_for_day is unmapped AND there is no updated_at -> rest_order_to_update skips it,
        // but the order still EXISTS at the broker, so its identity must be extractable.
        let raw = r#"{"id":"b-77","asset_id":"b0b6dd9d-8b9b-48a9-ba46-b9d54906e415","asset_class":"us_equity","time_in_force":"day","extended_hours":false,"side":"buy","order_type":"market","client_order_id":"capy-live","symbol":"AAPL","status":"done_for_day"}"#;
        assert!(rest_order_to_update(raw, &registry(), 1).unwrap().is_none());
        let r = order_ref(raw).unwrap();
        assert_eq!(r.id, "b-77");
        assert_eq!(r.client_order_id, "capy-live");
    }
}
