//! Golden replay test for broker order updates (sub-project A) — the analogue
//! of `golden_replay.rs` for the trading `/stream`.
//!
//! Replays a committed REAL capture (`tests/fixtures/alpaca_trade_updates.ndjson`,
//! genuine Alpaca paper `trade_updates` binary-frame payloads decoded to JSON —
//! see `PROVENANCE.md`) through the SAME decoder the live feed handler and
//! `tools/replay` use (`marketdata::broker_orders::decode_order_update`), then
//! asserts the emitted `BrokerOrderUpdate`s byte-match a committed golden
//! (`tests/fixtures/expected_updates.json`). Runs fully offline — no broker, no
//! network — so it's part of `cargo test --workspace` and runs in CI.
//!
//! These are captured real frames, never hand-written (LESSONS §1): the fixture
//! is exactly what the paper account emitted for an equity fill, an equity
//! limit + cancel, and a crypto fill. It is the regression guard for the
//! decoder's real-world edge cases (duplicate `timestamp`/`at` and
//! `order_type`/`type` fields, present `event_id`, slashed crypto symbol).
//!
//! Regenerate the golden after a legitimate decoder change:
//! `GOLDEN_UPDATE=1 cargo test -p replay --test golden_broker_replay`

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use contracts::proto::broker::BrokerOrderUpdate;
use contracts::registry::Registry;
use marketdata::broker_orders::decode_order_update;
use marketdata::capture::CapturedFrame;

/// Serializable mirror of `BrokerOrderUpdate` (prost types have no `Serialize`).
/// `raw` is intentionally omitted — it's the verbatim input frame, so echoing it
/// into the golden would just duplicate the fixture and bury the normalized
/// fields this test exists to pin.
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
    position_qty: String,
    execution_id: String,
    ts_event_ns: i64,
    ts_recv_ns: i64,
    event_id: String,
    exec_price: String,
    exec_qty: String,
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
            position_qty: u.position_qty,
            execution_id: u.execution_id,
            ts_event_ns: u.ts_event_ns,
            ts_recv_ns: u.ts_recv_ns,
            event_id: u.event_id,
            exec_price: u.exec_price,
            exec_qty: u.exec_qty,
        }
    }
}

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// Outcome of replaying the fixture: the normalized updates in file order, plus
/// the counts of frames that skipped (control frames) or failed to decode.
struct Replay {
    updates: Vec<UpdateView>,
    skipped: usize,
    malformed: usize,
}

/// Replay the committed capture through the shared decoder, threading each
/// frame's captured `ts_recv_ns` so the output is reproducible from the wire
/// bytes alone. Preserves file (time) order — an order lifecycle is sequential.
fn replay_fixture() -> Replay {
    let registry = Registry::load_default().expect("load default registry");
    let raw = fs::read_to_string(fixture_path("alpaca_trade_updates.ndjson"))
        .expect("read broker golden fixture");

    let mut result = Replay {
        updates: Vec::new(),
        skipped: 0,
        malformed: 0,
    };
    for line in raw.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let frame =
            CapturedFrame::from_ndjson_line(line).expect("parse CapturedFrame from fixture line");
        assert_eq!(
            frame.source, "alpaca_orders",
            "fixture should contain only broker frames"
        );
        match decode_order_update(&frame.payload, &registry, frame.ts_recv_ns) {
            Ok(Some(update)) => result.updates.push(update.into()),
            Ok(None) => result.skipped += 1,
            Err(_) => result.malformed += 1,
        }
    }
    result
}

#[test]
fn replaying_the_captured_orders_yields_byte_identical_updates() {
    let replay = replay_fixture();

    // Every real frame must decode — a decoder that silently drops real frames
    // (as the pre-fix duplicate-field bug did) must fail loudly here.
    assert_eq!(replay.malformed, 0, "real frames failed to decode");
    // This capture is pure `trade_updates` — no control frames were teed — so
    // every frame should have produced an update, none skipped.
    assert_eq!(replay.skipped, 0, "unexpected control frame in fixture");
    assert!(
        !replay.updates.is_empty(),
        "replay produced no updates at all"
    );

    let events: Vec<&str> = replay.updates.iter().map(|u| u.event.as_str()).collect();
    assert!(events.contains(&"new"), "expected a `new` event");
    assert!(events.contains(&"fill"), "expected a `fill` event");
    assert!(events.contains(&"canceled"), "expected a `canceled` event");

    // The registry resolved both an equity and the slashed crypto symbol.
    let instruments: Vec<&str> = replay
        .updates
        .iter()
        .map(|u| u.instrument_id.as_str())
        .collect();
    assert!(instruments.contains(&"AAPL.US"), "expected AAPL.US updates");
    assert!(
        instruments.contains(&"BTC-USD.X"),
        "expected BTC-USD.X updates (slashed BTC/USD resolved)"
    );

    let actual_json = serde_json::to_string_pretty(&replay.updates).expect("serialize updates");
    let golden_path = fixture_path("expected_updates.json");

    if std::env::var_os("GOLDEN_UPDATE").is_some() {
        fs::write(&golden_path, format!("{actual_json}\n")).expect("write golden fixture");
        return;
    }

    let expected_json = fs::read_to_string(&golden_path).unwrap_or_else(|err| {
        panic!(
            "reading golden fixture {}: {err}; regenerate with GOLDEN_UPDATE=1",
            golden_path.display()
        )
    });

    assert_eq!(
        actual_json.trim_end(),
        expected_json.trim_end(),
        "golden mismatch; if the decoder legitimately changed, regenerate with GOLDEN_UPDATE=1"
    );
}
