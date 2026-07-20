//! Offline reconcile golden: convert a REAL captured `GET /v2/orders` response
//! through `reconcile::convert::rest_order_to_update` and assert the produced
//! `BrokerOrderUpdate` batch byte-matches a frozen golden. Ties real broker REST
//! truth to the RECONCILE synthetics it must produce. Fully offline, in CI.
//!
//! Regenerate after a legitimate convert change:
//! `GOLDEN_RECONCILE=1 cargo test -p core-api --test reconcile_golden`

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use contracts::proto::broker::BrokerOrderUpdate;
use contracts::registry::Registry;
use core_api::reconcile::convert::rest_order_to_update;

/// Serializable mirror of `BrokerOrderUpdate` (prost types have no `Serialize`).
/// `raw`/`ts_recv_ns` are omitted — non-deterministic across captures.
#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct UpdateView {
    event: String,
    idempotency_key: String,
    source: i32,
    broker_order_id: String,
    client_order_id: String,
    instrument_id: String,
    venue_symbol: String,
    side: String,
    order_type: String,
    order_class: String,
    qty: String,
    filled_qty: String,
    filled_avg_price: String,
    limit_px: String,
    stop_px: String,
    ts_event_ns: i64,
}

impl From<BrokerOrderUpdate> for UpdateView {
    fn from(u: BrokerOrderUpdate) -> Self {
        Self {
            event: u.event,
            idempotency_key: u.idempotency_key,
            source: u.source,
            broker_order_id: u.broker_order_id,
            client_order_id: u.client_order_id,
            instrument_id: u.instrument_id,
            venue_symbol: u.venue_symbol,
            side: u.side,
            order_type: u.order_type,
            order_class: u.order_class,
            qty: u.qty,
            filled_qty: u.filled_qty,
            filled_avg_price: u.filled_avg_price,
            limit_px: u.limit_px,
            stop_px: u.stop_px,
            ts_event_ns: u.ts_event_ns,
        }
    }
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn convert_all() -> Vec<UpdateView> {
    let registry = Registry::load_default().expect("load registry");
    let raw = fs::read_to_string(fixture("alpaca_orders.json")).expect("read fixture");
    let orders: Vec<Box<RawValue>> = serde_json::from_str(&raw).expect("parse orders array");
    orders
        .iter()
        .filter_map(|o| rest_order_to_update(o.get(), &registry, 0).expect("convert order"))
        .map(UpdateView::from)
        .collect()
}

#[test]
fn real_orders_convert_to_the_expected_reconcile_updates() {
    let views = convert_all();
    assert!(
        !views.is_empty(),
        "no reconcile updates produced from the fixture"
    );
    // Every produced update is a RECONCILE synthetic with a recon: key.
    use contracts::proto::broker::Source;
    assert!(views.iter().all(|v| v.source == Source::Reconcile as i32));
    assert!(views
        .iter()
        .all(|v| v.idempotency_key.starts_with("recon:")));

    let actual = serde_json::to_string_pretty(&views).expect("serialize");
    let golden = fixture("expected_reconcile.json");
    if std::env::var_os("GOLDEN_RECONCILE").is_some() {
        fs::write(&golden, format!("{actual}\n")).expect("write golden");
        return;
    }
    let expected = fs::read_to_string(&golden).unwrap_or_else(|err| {
        panic!(
            "reading golden {}: {err}; regenerate with GOLDEN_RECONCILE=1",
            golden.display()
        )
    });
    assert_eq!(
        actual.trim_end(),
        expected.trim_end(),
        "golden mismatch; if convert legitimately changed, regenerate with GOLDEN_RECONCILE=1"
    );
}
