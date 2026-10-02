//! Alpaca trading `/stream` `trade_updates` frames, normalized to the canonical
//! [`BrokerOrderUpdate`] wire type (`broker.order_updates.v1`).
//!
//! Unlike the market-data v2 stream (a `T`-tagged batch array), the trading
//! `/stream` sends **per-message** JSON objects keyed on a top-level `stream`
//! field, so this mirrors the single-message `coinbase::parse_quote` shape, not
//! `alpaca::decode_trade_batch`.
//!
//! This is a FAITHFUL normalizer (design spec, LESSONS §1): every
//! `trade_updates` frame is forwarded, `event` is preserved verbatim (never
//! narrowed to an enum), and a money/qty field that is absent or unparseable is
//! emitted as `""` ("absent") rather than crashing the frame. The only hard
//! errors are a structurally unparseable frame and an auth rejection.

use serde::Deserialize;
use serde_json::value::RawValue;
use thiserror::Error;

use contracts::proto::broker::{BrokerOrderUpdate, Source};
use contracts::registry::Registry;

use crate::decimal::money_string;
use crate::time::rfc3339_to_unix_ns;

/// The venue key these frames resolve against in the instrument registry. The
/// registry maps both slashed (`BTC/USD`) and slashless order-stream
/// (`BTCUSD`) Alpaca symbols to the same canonical id (LESSONS §3).
const VENUE: &str = "alpaca";

/// A `trade_updates` frame was structurally invalid, or the stream refused our
/// credentials. `Ok(None)` (not an error) covers control frames we simply skip
/// (`authorization` ok, `listening`, any other `stream`); a genuine order
/// update always decodes to `Ok(Some(_))` — even for an unknown symbol or an
/// unparseable money field, which degrade to empty strings rather than error.
#[derive(Debug, Error)]
pub enum OrderUpdateError {
    #[error("malformed broker frame: {0}")]
    Malformed(#[from] serde_json::Error),
    #[error("broker stream auth rejected: status {0:?}")]
    AuthRejected(String),
}

/// Just the top-level `stream` discriminator, parsed first so we can route
/// before committing to a full frame shape.
#[derive(Deserialize)]
struct StreamTag<'a> {
    stream: &'a str,
}

/// The `authorization` control frame: `{"stream":"authorization","data":{"status":"authorized",...}}`.
#[derive(Deserialize)]
struct AuthFrame {
    data: AuthData,
}

#[derive(Deserialize)]
struct AuthData {
    #[serde(default)]
    status: String,
}

/// A `trade_updates` frame: `{"stream":"trade_updates","data":{...}}`.
#[derive(Deserialize)]
struct UpdateFrame<'a> {
    #[serde(borrow)]
    data: TradeUpdate<'a>,
}

/// The `data` payload of a `trade_updates` frame. Money/qty are held as raw JSON
/// so they never pass through f64 before validation into decimals.
///
/// Real frames carry BOTH `timestamp` and `at` (same instant), so these are two
/// distinct fields, not an alias — a serde alias would see the field twice and
/// fail with a duplicate-field error. We prefer `timestamp`, falling back to
/// `at`. Real frames also carry `event_id`, which we surface (the historical
/// LESSONS §1 "no event_id" doesn't hold for this API version).
#[derive(Deserialize)]
struct TradeUpdate<'a> {
    event: String,
    #[serde(default)]
    timestamp: Option<String>,
    #[serde(default)]
    at: Option<String>,
    #[serde(default)]
    event_id: Option<String>,
    #[serde(default)]
    execution_id: Option<String>,
    #[serde(default, borrow)]
    position_qty: Option<&'a RawValue>,
    // Per-execution price/qty for THIS fill event (`data.price`/`data.qty`),
    // present only on fill/partial_fill. Distinct from the order's CUMULATIVE
    // `filled_avg_price`/`filled_qty` — a multi-fill order's per-execution price
    // is not the blended average, so the OMS needs both.
    #[serde(default, borrow)]
    price: Option<&'a RawValue>,
    #[serde(default, borrow)]
    qty: Option<&'a RawValue>,
    #[serde(default, borrow)]
    order: Option<Order<'a>>,
}

/// The nested `order` object. `order_type` accepts the `type` alias Alpaca also
/// sends. All fields default so a partial order (some events omit some fields)
/// still decodes.
#[derive(Deserialize, Default)]
struct Order<'a> {
    #[serde(default)]
    id: String,
    #[serde(default)]
    client_order_id: String,
    #[serde(default)]
    symbol: String,
    /// `us_equity` / `crypto`. Real frames carry it; it is what lets an
    /// equity outside `instruments.yaml` resolve to its synthetic `SYM.US`
    /// id (DECISIONS 20) without misfiling an unknown crypto symbol.
    #[serde(default)]
    asset_class: Option<String>,
    #[serde(default)]
    side: Option<String>,
    // Real frames carry BOTH `order_type` and `type` (same value); two distinct
    // fields, not an alias, or serde fails with a duplicate-field error. Prefer
    // `order_type`, fall back to `type`.
    #[serde(default)]
    order_type: Option<String>,
    #[serde(default, rename = "type")]
    type_field: Option<String>,
    #[serde(default)]
    order_class: Option<String>,
    #[serde(default, borrow)]
    qty: Option<&'a RawValue>,
    #[serde(default, borrow)]
    filled_qty: Option<&'a RawValue>,
    #[serde(default, borrow)]
    filled_avg_price: Option<&'a RawValue>,
    #[serde(default, borrow)]
    limit_price: Option<&'a RawValue>,
    #[serde(default, borrow)]
    stop_price: Option<&'a RawValue>,
}

/// Decode one raw trading-`/stream` frame into a normalized [`BrokerOrderUpdate`].
///
/// - `authorization` frame with `status == "authorized"` → `Ok(None)` (a
///   successful handshake ack, nothing to publish).
/// - `authorization` frame with any other status → `Err(AuthRejected)` so the
///   socket task can log/alert and back off (LESSONS §1: a silently-ignored
///   auth failure hangs forever).
/// - `listening` (subscription ack) and any other `stream` value → `Ok(None)`.
/// - `trade_updates` → `Ok(Some(update))`, always — an unknown venue symbol
///   leaves `instrument_id` empty (the raw `venue_symbol` is preserved), and an
///   absent/unparseable money field degrades to `""`. Nothing about a real
///   order update is dropped.
/// - structurally unparseable / unexpected shape → `Err(Malformed)`.
///
/// `ts_recv_ns` is the caller's read of the local clock when the frame arrived;
/// it is also the fallback `ts_event_ns` when the frame carries no parseable
/// timestamp, so an update is never stamped at the Unix epoch.
pub fn decode_order_update(
    text: &str,
    registry: &Registry,
    ts_recv_ns: i64,
) -> Result<Option<BrokerOrderUpdate>, OrderUpdateError> {
    let tag: StreamTag = serde_json::from_str(text)?;
    match tag.stream {
        "authorization" => {
            let frame: AuthFrame = serde_json::from_str(text)?;
            if frame.data.status.eq_ignore_ascii_case("authorized") {
                Ok(None)
            } else {
                Err(OrderUpdateError::AuthRejected(frame.data.status))
            }
        }
        "trade_updates" => {
            let frame: UpdateFrame = serde_json::from_str(text)?;
            Ok(Some(normalize(frame.data, registry, ts_recv_ns, text)))
        }
        // `listening` (subscription ack) and anything else are control frames we
        // acknowledge by skipping — not order updates, not errors.
        _ => Ok(None),
    }
}

/// Build a [`BrokerOrderUpdate`] from a parsed `trade_updates` payload. Pure and
/// total: every field either normalizes or degrades to empty — it cannot fail.
fn normalize(
    update: TradeUpdate,
    registry: &Registry,
    ts_recv_ns: i64,
    raw: &str,
) -> BrokerOrderUpdate {
    let order = update.order.unwrap_or_default();

    let venue_symbol = order.symbol;
    let instrument_id = if venue_symbol.is_empty() {
        String::new()
    } else {
        registry
            .resolve_broker(VENUE, &venue_symbol, order.asset_class.as_deref())
            .map(|id| id.into_owned())
            .unwrap_or_default()
    };

    // Event clock: prefer `timestamp`, fall back to `at`, then to our receive
    // clock when the frame has no parseable timestamp — so the idempotency key
    // and ts_event_ns are stable and never epoch-zero.
    let ts_event_ns = update
        .timestamp
        .as_deref()
        .or(update.at.as_deref())
        .and_then(|t| rfc3339_to_unix_ns(t).ok())
        .unwrap_or(ts_recv_ns);

    // Synthesize a stable key from the most specific order reference available.
    // The `:` delimiter is unambiguous for today's inputs — the broker `id` is a
    // UUID, `event` is a fixed lowercase token set, and `client_order_id` is ours
    // to shape (the submission arm, sub-project D, MUST keep it `:`-free, e.g. a
    // UUID). If D ever needs `:` in a client order id, switch to a length-prefixed
    // or percent-encoded join here. (`event_id` is preferred by consumers when
    // present, but this synthesized key stays the durable fallback — LESSONS §1.)
    let order_ref = if !order.client_order_id.is_empty() {
        order.client_order_id.as_str()
    } else if !order.id.is_empty() {
        order.id.as_str()
    } else {
        "unknown"
    };
    let idempotency_key = format!("stream:{order_ref}:{}:{ts_event_ns}", update.event);

    BrokerOrderUpdate {
        event: update.event,
        idempotency_key,
        source: Source::Stream as i32,
        broker_order_id: order.id,
        client_order_id: order.client_order_id,
        instrument_id,
        venue_symbol,
        side: normalize_token(order.side),
        order_type: normalize_token(order.order_type.or(order.type_field)),
        order_class: normalize_token(order.order_class),
        qty: money_or_empty(order.qty),
        filled_qty: money_or_empty(order.filled_qty),
        filled_avg_price: money_or_empty(order.filled_avg_price),
        limit_px: money_or_empty(order.limit_price),
        stop_px: money_or_empty(order.stop_price),
        position_qty: money_or_empty(update.position_qty),
        execution_id: update.execution_id.unwrap_or_default(),
        ts_event_ns,
        ts_recv_ns,
        raw: raw.to_string(),
        event_id: update.event_id.unwrap_or_default(),
        exec_price: money_or_empty(update.price),
        exec_qty: money_or_empty(update.qty),
    }
}

/// Canonical decimal string for a raw money/qty scalar, or `""` when the field
/// is absent (missing key or JSON `null`) or fails to parse. Degrade, never
/// crash (LESSONS §1/§4).
fn money_or_empty(raw: Option<&RawValue>) -> String {
    raw.and_then(|r| money_string(r).ok()).unwrap_or_default()
}

/// Lower-case an optional enum-ish token (side/order_type/order_class), or `""`
/// when absent. Preserves the raw value otherwise — no narrowing to a closed set.
fn normalize_token(value: Option<String>) -> String {
    value.map(|s| s.to_ascii_lowercase()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry() -> Registry {
        Registry::load_default().unwrap()
    }

    // NOTE: these frames are representative of Alpaca's documented `trade_updates`
    // shape, used to pin the normalizer's field mapping and degrade behavior.
    // The authoritative fixtures are REAL captured paper frames frozen under
    // tools/replay/tests/fixtures/ with the golden replay test (design spec).

    const AUTHORIZED: &str =
        r#"{"stream":"authorization","data":{"status":"authorized","action":"authenticate"}}"#;

    const UNAUTHORIZED: &str =
        r#"{"stream":"authorization","data":{"status":"unauthorized","action":"authenticate"}}"#;

    const LISTENING: &str = r#"{"stream":"listening","data":{"streams":["trade_updates"]}}"#;

    // A crypto fill. Slashless `BTCUSD` must resolve to the canonical id; money
    // fields are quoted strings; execution_id/position_qty are present.
    const CRYPTO_FILL: &str = r#"{"stream":"trade_updates","data":{"event":"fill","timestamp":"2024-06-01T12:00:00.123456Z","execution_id":"exec-9","position_qty":"1.5","order":{"id":"ord-1","client_order_id":"my-ref-1","symbol":"BTCUSD","side":"buy","type":"market","order_class":"simple","qty":"1.5","filled_qty":"1.5","filled_avg_price":"50000.25","limit_price":null,"stop_price":null}}}"#;

    #[test]
    fn authorized_frame_is_skipped_not_errored() {
        assert!(decode_order_update(AUTHORIZED, &registry(), 0)
            .unwrap()
            .is_none());
    }

    #[test]
    fn unauthorized_frame_is_an_auth_rejection() {
        let err = decode_order_update(UNAUTHORIZED, &registry(), 0).unwrap_err();
        assert!(matches!(err, OrderUpdateError::AuthRejected(status) if status == "unauthorized"));
    }

    #[test]
    fn listening_control_frame_is_skipped_not_errored() {
        assert!(decode_order_update(LISTENING, &registry(), 0)
            .unwrap()
            .is_none());
    }

    #[test]
    fn crypto_fill_normalizes_to_canonical_fields() {
        let update = decode_order_update(CRYPTO_FILL, &registry(), 1_717_243_200_500_000_000)
            .unwrap()
            .unwrap();
        assert_eq!(update.event, "fill");
        assert_eq!(update.source, Source::Stream as i32);
        assert_eq!(update.broker_order_id, "ord-1");
        assert_eq!(update.client_order_id, "my-ref-1");
        assert_eq!(update.instrument_id, "BTC-USD.X");
        assert_eq!(update.venue_symbol, "BTCUSD");
        assert_eq!(update.side, "buy");
        assert_eq!(update.order_type, "market");
        assert_eq!(update.order_class, "simple");
        assert_eq!(update.qty, "1.5");
        assert_eq!(update.filled_qty, "1.5");
        assert_eq!(update.filled_avg_price, "50000.25");
        assert_eq!(update.limit_px, "");
        assert_eq!(update.stop_px, "");
        assert_eq!(update.position_qty, "1.5");
        assert_eq!(update.execution_id, "exec-9");
        assert_eq!(update.ts_event_ns, 1_717_243_200_123_456_000);
        assert_eq!(update.ts_recv_ns, 1_717_243_200_500_000_000);
        assert_eq!(update.raw, CRYPTO_FILL);
    }

    #[test]
    fn idempotency_key_is_stable_across_decodes_and_prefers_client_order_id() {
        let a = decode_order_update(CRYPTO_FILL, &registry(), 111)
            .unwrap()
            .unwrap();
        let b = decode_order_update(CRYPTO_FILL, &registry(), 222)
            .unwrap()
            .unwrap();
        // Stable across re-decode even with a different receive clock, because
        // the key is built from the event clock, not ts_recv_ns.
        assert_eq!(a.idempotency_key, b.idempotency_key);
        assert_eq!(
            a.idempotency_key,
            "stream:my-ref-1:fill:1717243200123456000"
        );
    }

    // A real-shaped frame (from a live paper capture): carries BOTH `timestamp`
    // and `at` (a serde alias would fail with a duplicate-field error) plus a
    // broker-native `event_id`. Slashed `BTC/USD` in the order stream — the
    // trading stream, unlike the historical assumption, sends the slashed symbol.
    const REAL_CRYPTO_FILL: &str = r#"{"stream":"trade_updates","data":{"at":"2026-07-10T17:46:34.801768Z","event_id":"01KX6J6TXHGKZD4TNE9D114E40","event":"fill","timestamp":"2026-07-10T17:46:34.795440410Z","order":{"id":"ce8cec69-6299-4dab-9512-4ebbec4f3d23","client_order_id":"cap-cx-mkt-1","symbol":"BTC/USD","asset_class":"crypto","qty":"0.0000856","filled_qty":"0.0000856","filled_avg_price":"116822.5","order_class":"","order_type":"market","type":"market","side":"buy","limit_price":null,"stop_price":null,"status":"filled"},"price":"116822.5","qty":"0.0000856","position_qty":"0.0000856","execution_id":"75901f7e-172d-4d0a-97d2-9e6ed6519c05"}}"#;

    #[test]
    fn real_frame_with_both_timestamp_and_at_decodes_and_surfaces_event_id() {
        let update = decode_order_update(REAL_CRYPTO_FILL, &registry(), 0)
            .unwrap()
            .unwrap();
        assert_eq!(update.event, "fill");
        assert_eq!(update.instrument_id, "BTC-USD.X");
        assert_eq!(update.venue_symbol, "BTC/USD");
        assert_eq!(update.filled_avg_price, "116822.5");
        // Per-execution price/qty (data.price/data.qty), distinct typed fields.
        assert_eq!(update.exec_price, "116822.5");
        assert_eq!(update.exec_qty, "0.0000856");
        assert_eq!(update.event_id, "01KX6J6TXHGKZD4TNE9D114E40");
        // Prefers `timestamp` (…795440410Z) over `at` (…801768Z).
        assert_eq!(update.ts_event_ns, 1_783_705_594_795_440_410);
        // Synthesized key stays independent of the broker-native event_id.
        assert_eq!(
            update.idempotency_key,
            "stream:cap-cx-mkt-1:fill:1783705594795440410"
        );
    }

    #[test]
    fn unknown_symbol_is_forwarded_with_empty_instrument_id() {
        let frame = r#"{"stream":"trade_updates","data":{"event":"new","timestamp":"2024-06-01T12:00:00Z","order":{"id":"ord-2","client_order_id":"ref-2","symbol":"WOOF","side":"buy","type":"limit","qty":"3","limit_price":"1.23"}}}"#;
        let update = decode_order_update(frame, &registry(), 0).unwrap().unwrap();
        assert_eq!(update.instrument_id, "");
        assert_eq!(update.venue_symbol, "WOOF");
        assert_eq!(update.event, "new");
        assert_eq!(update.limit_px, "1.23");
    }

    #[test]
    fn unregistered_us_equity_resolves_to_its_synthetic_id() {
        // DECISIONS 20: a us_equity outside instruments.yaml is `SYM.US`.
        let frame = r#"{"stream":"trade_updates","data":{"event":"fill","timestamp":"2024-06-01T12:00:00Z","order":{"id":"ord-6","client_order_id":"ref-6","symbol":"F","asset_class":"us_equity","side":"buy","type":"market","qty":"1"}}}"#;
        let update = decode_order_update(frame, &registry(), 0).unwrap().unwrap();
        assert_eq!(update.instrument_id, "F.US");
        assert_eq!(update.venue_symbol, "F");
    }

    #[test]
    fn unknown_crypto_symbol_is_never_filed_as_an_equity() {
        let frame = r#"{"stream":"trade_updates","data":{"event":"new","timestamp":"2024-06-01T12:00:00Z","order":{"id":"ord-7","client_order_id":"ref-7","symbol":"WOOFUSD","asset_class":"crypto","side":"buy","type":"market","qty":"1"}}}"#;
        let update = decode_order_update(frame, &registry(), 0).unwrap().unwrap();
        assert_eq!(update.instrument_id, "");
    }

    #[test]
    fn a_registered_symbol_keeps_its_registry_id_whatever_the_class() {
        let frame = r#"{"stream":"trade_updates","data":{"event":"new","timestamp":"2024-06-01T12:00:00Z","order":{"id":"ord-8","client_order_id":"ref-8","symbol":"AAPL","asset_class":"us_equity","side":"buy","type":"market","qty":"1"}}}"#;
        let update = decode_order_update(frame, &registry(), 0).unwrap().unwrap();
        assert_eq!(update.instrument_id, "AAPL.US");
    }

    #[test]
    fn unparseable_money_degrades_to_empty_string() {
        let frame = r#"{"stream":"trade_updates","data":{"event":"new","timestamp":"2024-06-01T12:00:00Z","order":{"id":"ord-3","client_order_id":"ref-3","symbol":"AAPL","side":"buy","type":"limit","qty":"not-a-number","limit_price":"oops"}}}"#;
        let update = decode_order_update(frame, &registry(), 0).unwrap().unwrap();
        assert_eq!(update.instrument_id, "AAPL.US");
        assert_eq!(update.qty, "");
        assert_eq!(update.limit_px, "");
    }

    #[test]
    fn missing_timestamp_falls_back_to_recv_clock() {
        let frame = r#"{"stream":"trade_updates","data":{"event":"new","order":{"id":"ord-4","client_order_id":"ref-4","symbol":"AAPL","side":"buy","type":"market"}}}"#;
        let update = decode_order_update(frame, &registry(), 4242)
            .unwrap()
            .unwrap();
        assert_eq!(update.ts_event_ns, 4242);
        assert_eq!(update.idempotency_key, "stream:ref-4:new:4242");
    }

    #[test]
    fn accepts_the_at_timestamp_alias() {
        let frame = r#"{"stream":"trade_updates","data":{"event":"accepted","at":"2024-06-01T12:00:00Z","order":{"id":"ord-5","client_order_id":"ref-5","symbol":"AAPL","side":"buy","type":"market"}}}"#;
        let update = decode_order_update(frame, &registry(), 0).unwrap().unwrap();
        assert_eq!(update.ts_event_ns, 1_717_243_200_000_000_000);
    }

    #[test]
    fn malformed_frame_is_an_error() {
        assert!(decode_order_update("not json", &registry(), 0).is_err());
    }
}
