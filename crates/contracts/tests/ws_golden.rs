//! The shared `contracts::ws` types must parse the frames the gateway really
//! sends — not the frames we imagine it sends.
//!
//! `crates/contracts/tests/fixtures/gateway_ws_frames.ndjson` is a real
//! capture from a running gateway (see `PROVENANCE.md` beside it). This test
//! is the reason the capture exists: the legacy system's hand-written
//! fixtures stayed green while real frames failed (docs/legacy/LESSONS.md).

use contracts::ws::{OrderUpdate, PositionUpdate};

const FRAMES: &str = include_str!("fixtures/gateway_ws_frames.ndjson");

fn frames() -> impl Iterator<Item = (usize, serde_json::Value)> {
    FRAMES
        .lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
        .map(|(i, l)| {
            let v: serde_json::Value = serde_json::from_str(l)
                .unwrap_or_else(|e| panic!("line {}: not JSON: {e}: {l}", i + 1));
            (i + 1, v)
        })
}

#[test]
fn the_fixture_is_not_empty() {
    assert!(frames().count() > 0, "captured fixture has no frames");
}

#[test]
fn every_frame_carries_a_type_tag() {
    for (line, v) in frames() {
        assert!(
            v.get("type").and_then(|t| t.as_str()).is_some(),
            "line {line}: frame has no `type` tag: {v}"
        );
    }
}

#[test]
fn every_captured_order_deserializes_into_the_shared_type() {
    let mut seen = 0usize;
    for (line, v) in frames() {
        let candidates: Vec<serde_json::Value> = match v["type"].as_str() {
            Some("order.update") => vec![v.clone()],
            Some("snapshot") => v["orders"].as_array().cloned().unwrap_or_default(),
            _ => Vec::new(),
        };
        for c in candidates {
            let parsed: OrderUpdate = serde_json::from_value(c.clone()).unwrap_or_else(|e| {
                panic!("line {line}: order does not fit OrderUpdate: {e}: {c}")
            });
            assert!(!parsed.order_id.is_empty(), "line {line}: empty order_id");
            assert!(
                !parsed.instrument_id.is_empty(),
                "line {line}: empty instrument_id"
            );
            seen += 1;
        }
    }
    // Zero is allowed: see PROVENANCE.md, which records explicitly when a
    // capture could not produce order frames. The assertions above still ran
    // over whatever the capture DID contain.
    println!("validated {seen} captured order rows");
}

#[test]
fn every_captured_position_deserializes_into_the_shared_type() {
    let mut seen = 0usize;
    for (line, v) in frames() {
        let candidates: Vec<serde_json::Value> = match v["type"].as_str() {
            Some("position.update") => vec![v.clone()],
            Some("snapshot") => v["positions"].as_array().cloned().unwrap_or_default(),
            _ => Vec::new(),
        };
        for c in candidates {
            let parsed: PositionUpdate = serde_json::from_value(c.clone()).unwrap_or_else(|e| {
                panic!("line {line}: position does not fit PositionUpdate: {e}: {c}")
            });
            assert!(
                !parsed.instrument_id.is_empty(),
                "line {line}: empty instrument_id"
            );
            seen += 1;
        }
    }
    println!("validated {seen} captured position rows");
}

#[test]
fn no_captured_enum_value_is_the_empty_string() {
    // Finding I7's regression guard, pinned against real frames: the gateway
    // used to emit "" for an out-of-range side or status. A captured frame
    // with an empty `side`/`status` means the fix regressed or the fixture
    // predates it.
    for (line, v) in frames() {
        let rows: Vec<serde_json::Value> = match v["type"].as_str() {
            Some("order.update") => vec![v.clone()],
            Some("snapshot") => v["orders"].as_array().cloned().unwrap_or_default(),
            _ => Vec::new(),
        };
        for r in rows {
            assert_ne!(r["side"], "", "line {line}: empty side in {r}");
            assert_ne!(r["status"], "", "line {line}: empty status in {r}");
        }
    }
}
