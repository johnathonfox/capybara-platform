//! Offline golden for BACKLOG `F-26`: REAL Alpaca paper frames of a bracket
//! entry that filled in part and was then cancelled, captured by the
//! `paper-run` job on 2026-10-15 (see
//! `tests/fixtures/F26_ORDERS_PROVENANCE.md`), judged by `plan::coverage`, the
//! one definition the protective sweep and `GET /positions/protection` share.
//!
//! Fixtures are CAPTURED, never hand-written (LESSONS). The one test that
//! changes a frame re-keys statuses only and says so.

use std::fs;
use std::path::PathBuf;

use core_api::submit::protect::plan::{coverage, Coverage};
use rust_decimal::Decimal;
use serde_json::value::RawValue;
use serde_json::Value;

fn frame(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    serde_json::from_str(&fs::read_to_string(path).expect("read fixture")).expect("JSON")
}

/// A nested order (one parent, `legs` inside) as the sweep's flat `status=all`
/// list carries it: the legs lifted out beside a parent whose `legs` is null.
fn flat(parent: &Value) -> Vec<Value> {
    let mut p = parent.clone();
    p["legs"] = Value::Null;
    let mut out = vec![p];
    out.extend(parent["legs"].as_array().into_iter().flatten().cloned());
    out
}

fn list(name: &str) -> Vec<Value> {
    frame(name).as_array().expect("a list frame").clone()
}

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

/// The bracket's three members in a list frame, by the parent's id and its
/// legs' ids (from the nested capture of the same order).
fn members(orders: &[Value]) -> Vec<&Value> {
    let partial = frame("alpaca_orders_f26_partial.json");
    let mut ids = vec![partial["id"].clone()];
    ids.extend(
        partial["legs"]
            .as_array()
            .expect("legs")
            .iter()
            .map(|l| l["id"].clone()),
    );
    orders.iter().filter(|o| ids.contains(&o["id"])).collect()
}

/// About 13:38:10Z: the parent has filled 3 of 5 and rests; both legs are `held`
/// for the parent's full 5. The stop leg is dormant and the 3 filled shares
/// are pending: uncovered, and left to the leg, so nothing is armable. This
/// is the "still filling" core-api answered at that moment (uncovered 3).
#[test]
fn a_partly_filled_bracket_s_legs_wait_for_the_whole_entry() {
    let parent = frame("alpaca_orders_f26_partial.json");
    assert_eq!(parent["status"], "partially_filled");
    assert_eq!(
        (parent["qty"].as_str(), parent["filled_qty"].as_str()),
        (Some("5"), Some("3"))
    );
    for leg in parent["legs"].as_array().unwrap() {
        assert_eq!(leg["status"], "held", "{leg}");
        assert_eq!(leg["qty"], "5", "{leg}");
    }
    let cov = long_coverage(&flat(&parent));
    assert_eq!(
        (cov.active, cov.dormant, cov.pending_fill),
        (d("0"), d("5"), d("3"))
    );
    assert_eq!(cov.uncovered(d("3"), "buy"), d("3"));
    assert_eq!(cov.armable(d("3"), "buy"), Decimal::ZERO);
}

/// About 13:38:16Z, the `status=all` list the sweep reads, after core-api's
/// cancel: the parent is `canceled` with 3 filled, and Alpaca cancelled both
/// legs with it, 2 ms later. Nothing guards the 3 shares, and all 3 are
/// armable.
#[test]
fn cancelling_a_partly_filled_bracket_cancels_its_legs() {
    let orders = list("alpaca_orders_f26_canceled.json");
    let group = members(&orders);
    assert_eq!(group.len(), 3, "the parent and both legs are listed");
    for o in &group {
        assert_eq!(o["status"], "canceled", "{o}");
        assert_eq!(o["created_at"], group[0]["created_at"], "one pairing key");
    }
    let canceled_at = |o: &Value| o["canceled_at"].as_str().unwrap().to_string();
    let parent = group.iter().find(|o| o["side"] == "buy").unwrap();
    for leg in group.iter().filter(|o| o["side"] == "sell") {
        assert!(canceled_at(leg) >= canceled_at(parent), "{leg}");
    }
    let cov = long_coverage(&orders);
    assert_eq!(cov, Coverage::default());
    assert_eq!(cov.armable(d("3"), "buy"), d("3"));
}

/// About 13:38:57Z: the sweep's stop (`…-prot-0`, a plain GTC stop for 3 at the
/// bracket's 311.71) rests beside the dead group and covers the position.
#[test]
fn the_sweep_s_stop_covers_the_filled_shares() {
    let orders = list("alpaca_orders_f26_rearmed.json");
    let stop = orders
        .iter()
        .find(|o| o["client_order_id"].as_str().unwrap().ends_with("-prot-0"))
        .expect("the sweep's stop");
    assert_eq!(
        (
            stop["status"].as_str(),
            stop["type"].as_str(),
            stop["qty"].as_str(),
            stop["stop_price"].as_str(),
            stop["time_in_force"].as_str()
        ),
        (
            Some("new"),
            Some("stop"),
            Some("3"),
            Some("311.71"),
            Some("gtc")
        )
    );
    let cov = long_coverage(&orders);
    assert_eq!((cov.active, cov.dormant), (d("3"), d("0")));
    assert_eq!(cov.uncovered(d("3"), "buy"), Decimal::ZERO);
}

/// The 2 ms between the parent's cancel and its legs', and the expiry nobody
/// has measured: the captured cancel frame with the legs RE-KEYED to `held`
/// (status only). Never activated under a parent that will not fill again,
/// they guard nothing, so the 3 shares stay armable. Before `F-26` the stop
/// leg counted as active: the position read covered while unprotected.
#[test]
fn held_legs_under_the_cancelled_parent_guard_nothing() {
    let mut orders = list("alpaca_orders_f26_canceled.json");
    let leg_ids: Vec<Value> = members(&orders)
        .iter()
        .filter(|o| o["side"] == "sell")
        .map(|o| o["id"].clone())
        .collect();
    for o in orders.iter_mut().filter(|o| leg_ids.contains(&o["id"])) {
        o["status"] = Value::from("held");
    }
    let cov = long_coverage(&orders);
    assert_eq!(
        (cov.active, cov.dormant, cov.pending_fill),
        (d("0"), d("5"), d("0"))
    );
    assert_eq!(cov.armable(d("3"), "buy"), d("3"));
}
