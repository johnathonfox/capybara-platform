//! Offline golden for BACKLOG `F-20`: REAL `GET /v2/orders` frames from the
//! Alpaca paper account, captured by the `paper-run` job on 2026-10-14 (see
//! `tests/fixtures/F20_ORDERS_PROVENANCE.md`), judged by `plan::coverage`, the
//! one definition the protective sweep and `GET /positions/protection` share.
//!
//! The frames were read with `nested=true` (each leg inside its parent). The
//! sweep reads the same orders flat (`status=all` without `nested`, parents
//! and legs as unlinked top-level orders: `alpaca::live_orders_query`), so
//! [`flat`] lifts each leg out beside its parent, leaving the parent's `legs`
//! null as the flat list does, and changes nothing else.
//!
//! Fixtures are CAPTURED, never hand-written (LESSONS).

use std::fs;
use std::path::PathBuf;

use core_api::submit::protect::plan::{coverage, Coverage};
use rust_decimal::Decimal;
use serde_json::value::RawValue;
use serde_json::Value;

fn frame(name: &str) -> Vec<Value> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    serde_json::from_str(&fs::read_to_string(path).expect("read fixture"))
        .expect("the frame is a JSON array")
}

/// Every order in `frame` as the flat `status=all` list carries it.
fn flat(frame: &[Value]) -> Vec<Value> {
    let mut out = Vec::new();
    for o in frame {
        let mut parent = o.clone();
        parent["legs"] = Value::Null;
        out.push(parent);
        out.extend(o["legs"].as_array().into_iter().flatten().cloned());
    }
    out
}

/// A long's coverage (an entry side of `buy`) over `orders`.
fn long_coverage(orders: &[Value]) -> Coverage {
    let raw: Vec<Box<RawValue>> = orders
        .iter()
        .map(|o| serde_json::value::to_raw_value(o).expect("re-serialise"))
        .collect();
    coverage(&raw, "buy").expect("buy is a recognised entry side")
}

fn d(s: &str) -> Decimal {
    s.parse().expect("decimal")
}

fn coverage_of(active: &str, dormant: &str) -> Coverage {
    Coverage {
        active: d(active),
        dormant: d(dormant),
        pending_fill: Decimal::ZERO,
        unpaired_parents: 0,
    }
}

/// The `f20` scenario's frame, read 13:46:47-13:47:01 UTC: a 2-share long, the stop the
/// sweep re-armed for it (`-prot-1`, a plain stop), and Y, a bracket buy
/// limit of 2 resting ~10% under the market with both legs `held`. Y's stop
/// leg is dormant: only the re-armed stop guards the long.
#[test]
fn a_resting_bracket_s_stop_leg_is_dormant_beside_the_re_armed_stop() {
    let orders = flat(&frame("alpaca_orders_f20_resting.json"));
    let cov = long_coverage(&orders);
    assert_eq!(cov, coverage_of("2", "2"));
    assert_eq!(cov.uncovered(d("2"), "buy"), Decimal::ZERO);
    assert_eq!(cov.armable(d("2"), "buy"), Decimal::ZERO);

    // The sweep's read one pass earlier, before it placed `-prot-1`: the
    // dormant leg alone guards nothing, so all 2 shares are armable. This is
    // the WARN core-api logged at 13:46:47 (position 2, active 0, dormant 2).
    let before: Vec<Value> = orders
        .into_iter()
        .filter(|o| o["order_class"] != "")
        .collect();
    let cov = long_coverage(&before);
    assert_eq!(cov, coverage_of("0", "2"));
    assert_eq!(cov.uncovered(d("2"), "buy"), d("2"));
    assert_eq!(cov.armable(d("2"), "buy"), d("2"));
}

/// Control B: a market bracket of 1 that filled. Its take-profit is `new` and
/// its stop `held` (the OCO pair), and with the parent filled that held stop
/// is active protection: the sweep pass after it counted `broker_holds`.
#[test]
fn a_filled_bracket_s_held_stop_leg_is_active() {
    let cov = long_coverage(&flat(&frame("alpaca_orders_f20_bracket_filled.json")));
    assert_eq!(cov, coverage_of("1", "0"));
    assert_eq!(cov.uncovered(d("1"), "buy"), Decimal::ZERO);
}

/// Control A: a market OTO of 1 that filled; its stop leg went `new`.
#[test]
fn a_filled_oto_s_stop_leg_is_active() {
    let cov = long_coverage(&flat(&frame("alpaca_orders_f20_oto_filled.json")));
    assert_eq!(cov, coverage_of("1", "0"));
}

/// Control C: an OTO buy limit of 1 resting under the market; its stop leg
/// is `held` and dormant.
#[test]
fn a_resting_oto_s_stop_leg_is_dormant() {
    let cov = long_coverage(&flat(&frame("alpaca_orders_f20_oto_resting.json")));
    assert_eq!(cov, coverage_of("0", "1"));
}

/// What `coverage` pairs on: in every captured group, parent and legs share
/// one `created_at` byte for byte and one `order_class`. An OTO is `oto` on
/// both (PLAN's open question), and Alpaca also stamps each member with a
/// shared `group_id` and its `group_role`, which `coverage` does not read.
#[test]
fn every_captured_group_shares_its_created_at_and_order_class() {
    for (name, class, roles) in [
        (
            "alpaca_orders_f20_resting.json",
            "bracket",
            &["take_profit", "stop_loss"][..],
        ),
        (
            "alpaca_orders_f20_bracket_filled.json",
            "bracket",
            &["take_profit", "stop_loss"][..],
        ),
        (
            "alpaca_orders_f20_oto_filled.json",
            "oto",
            &["stop_loss"][..],
        ),
        (
            "alpaca_orders_f20_oto_resting.json",
            "oto",
            &["stop_loss"][..],
        ),
    ] {
        let parents: Vec<Value> = frame(name)
            .into_iter()
            .filter(|o| o["legs"].is_array())
            .collect();
        assert_eq!(parents.len(), 1, "{name}: one advanced order");
        let parent = &parents[0];
        assert_eq!(parent["order_class"], class, "{name}");
        assert_eq!(parent["group_role"], "entry", "{name}");
        let group = parent["group_id"].as_str().expect("a group_id");
        let legs = parent["legs"].as_array().expect("legs");
        let leg_roles: Vec<&str> = legs
            .iter()
            .map(|l| l["group_role"].as_str().expect("a group_role"))
            .collect();
        assert_eq!(leg_roles, roles, "{name}");
        for leg in legs {
            assert_eq!(leg["created_at"], parent["created_at"], "{name}");
            assert_eq!(leg["order_class"], class, "{name}");
            assert_eq!(leg["group_id"], group, "{name}");
        }
    }
}
