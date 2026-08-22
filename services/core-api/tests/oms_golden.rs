//! A→B offline golden test: the slices meet with no network.
//!
//! Replays slice A's committed REAL capture
//! (`tools/replay/tests/fixtures/alpaca_trade_updates.ndjson`) through the SAME
//! decoder the feed handler uses (`marketdata::broker_orders::decode_order_update`),
//! folds each update through the OMS state machine
//! (`core_api::oms::state::apply`) exactly as the DB shell does (with
//! idempotency-key dedup), and asserts the emitted `OrderEvent` sequence
//! byte-matches a committed golden (`tests/fixtures/expected_order_events.json`).
//! Fully offline, in CI. Ties the real broker frames to the order lifecycle they
//! must produce.
//!
//! Regenerate after a legitimate state-machine change:
//! `GOLDEN_UPDATE=1 cargo test -p core-api --test oms_golden`

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use contracts::proto::orders::OrderEvent;
use contracts::registry::Registry;
use core_api::oms::state::{apply, OrderState, SubmissionRecord};
use marketdata::broker_orders::decode_order_update;
use marketdata::capture::CapturedFrame;

/// Serializable mirror of `OrderEvent` (prost types have no `Serialize`).
/// `account_id`/`strategy_id` are omitted — always empty in Phase 2.
///
/// `origin` is omitted too, and for a sharper reason. It is now derived from
/// the client order id (`oms::state::origin_of`), and this capture's ids are
/// `cap-eq-mkt-1`, `cap-eq-lim-1`, `cap-cx-mkt-1` — legible labels chosen by
/// hand for slice A's capture run, predating the `capy-<uuid>` convention the
/// submit path now enforces. Recording a derived origin against them would
/// stamp EXTERNAL — "somebody else placed this" — onto orders that were
/// genuinely ours, and freeze that claim into a committed golden where the next
/// reader would take it as fact.
///
/// This test exists to prove real broker frames produce the right ORDER
/// LIFECYCLE. Origin is not lifecycle, and this fixture cannot speak to it.
/// Classification is covered where it can be stated honestly, in
/// `oms::state`'s own tests.
#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct EventView {
    order_id: String,
    broker_order_id: String,
    instrument_id: String,
    side: i32,
    status: i32,
    qty: String,
    filled_qty: String,
    limit_px: String,
    avg_fill_px: String,
    reason: String,
    ts_ns: i64,
}

impl From<OrderEvent> for EventView {
    fn from(e: OrderEvent) -> Self {
        Self {
            order_id: e.order_id,
            broker_order_id: e.broker_order_id,
            instrument_id: e.instrument_id,
            side: e.side,
            status: e.status,
            qty: e.qty,
            filled_qty: e.filled_qty,
            limit_px: e.limit_px,
            avg_fill_px: e.avg_fill_px,
            reason: e.reason,
            ts_ns: e.ts_ns,
        }
    }
}

fn slice_a_fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tools/replay/tests/fixtures/alpaca_trade_updates.ndjson")
}

fn golden_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/expected_order_events.json")
}

/// Replay A's fixture through the decoder + OMS fold, returning the emitted
/// order events in order. Mirrors the DB shell: dedup on idempotency key, keep a
/// per-order projection, emit only on an advancing transition.
fn replay_to_events() -> Vec<EventView> {
    let registry = Registry::load_default().expect("load registry");
    let raw = fs::read_to_string(slice_a_fixture()).expect("read slice A fixture");

    let mut orders: HashMap<String, OrderState> = HashMap::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut events: Vec<EventView> = Vec::new();

    for line in raw.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let frame = CapturedFrame::from_ndjson_line(line).expect("parse capture line");
        let Some(update) = decode_order_update(&frame.payload, &registry, frame.ts_recv_ns)
            .expect("decode broker update")
        else {
            continue; // control frame
        };

        // Idempotency-key dedup, exactly as the DB ledger enforces.
        if !seen.insert(update.idempotency_key.clone()) {
            continue;
        }

        let order_id = if !update.client_order_id.is_empty() {
            update.client_order_id.clone()
        } else {
            update.broker_order_id.clone()
        };
        // This replay has no `order_submissions` behind it — it is an offline
        // fixture — and the view below omits origin/strategy for that reason.
        let outcome = apply(
            orders.get(&order_id).cloned(),
            &update,
            &SubmissionRecord::None,
        );
        orders.insert(order_id, outcome.next);
        if let Some(event) = outcome.emit {
            events.push(event.into());
        }
    }
    events
}

#[test]
fn slice_a_frames_produce_the_expected_order_events() {
    let events = replay_to_events();

    // Sanity: the capture holds an equity fill, a limit + cancel, and a crypto
    // fill — so the lifecycle must reach FILLED and CANCELED across instruments.
    assert!(!events.is_empty(), "no order events produced");
    use contracts::proto::orders::Status;
    assert!(
        events
            .iter()
            .any(|e| e.status == Status::Filled as i32 && e.instrument_id == "AAPL.US"),
        "expected an AAPL.US fill"
    );
    assert!(
        events
            .iter()
            .any(|e| e.status == Status::Filled as i32 && e.instrument_id == "BTC-USD.X"),
        "expected a BTC-USD.X fill"
    );
    assert!(
        events.iter().any(|e| e.status == Status::Canceled as i32),
        "expected a cancel"
    );

    let actual = serde_json::to_string_pretty(&events).expect("serialize events");
    if std::env::var_os("GOLDEN_UPDATE").is_some() {
        fs::write(golden_path(), format!("{actual}\n")).expect("write golden");
        return;
    }
    let expected = fs::read_to_string(golden_path()).unwrap_or_else(|err| {
        panic!(
            "reading golden {}: {err}; regenerate with GOLDEN_UPDATE=1",
            golden_path().display()
        )
    });
    assert_eq!(
        actual.trim_end(),
        expected.trim_end(),
        "golden mismatch; if the state machine legitimately changed, regenerate with GOLDEN_UPDATE=1"
    );
}
