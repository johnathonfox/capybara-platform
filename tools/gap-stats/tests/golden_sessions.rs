//! Session derivation against REAL captured bars.
//!
//! Synthetic bars cannot catch a broken regular-hours filter: they only contain
//! what the author remembered to put in. This fixture carries the pre-market
//! and after-hours prints too — about 59% of a US equity's 1m bars are outside
//! regular hours (`F-2`) — so a filter that silently stopped working would
//! change these numbers.
//!
//! Provenance and the independently computed expectations:
//! `tests/fixtures/PROVENANCE.md`.

use gap_stats::gap::overnight_gaps;
use gap_stats::sessions::{sessions_from_bars, Bar};
use rust_decimal::Decimal;

fn load() -> Vec<Bar> {
    include_str!("fixtures/SOXL_1m_bars.ndjson")
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).expect("fixture line is JSON");
            Bar {
                ts_ns: v["ts_ns"].as_i64().expect("ts_ns"),
                open: Decimal::from_str_exact(v["open"].as_str().expect("open")).expect("open dec"),
                close: Decimal::from_str_exact(v["close"].as_str().expect("close"))
                    .expect("close dec"),
            }
        })
        .collect()
}

fn d(s: &str) -> Decimal {
    Decimal::from_str_exact(s).unwrap()
}

#[test]
fn real_bars_fold_into_the_expected_regular_hours_sessions() {
    let sessions = sessions_from_bars(&load());
    let got: Vec<(Decimal, Decimal)> = sessions.iter().map(|s| (s.open_px, s.close_px)).collect();
    // Computed independently with Python + zoneinfo, not by the code under test.
    assert_eq!(
        got,
        vec![
            (d("132.57"), d("120.59")),
            (d("119.6"), d("122.195")),
            (d("126.465"), d("120.625")),
            (d("104.51"), d("106.36")),
            (d("103.11"), d("106.82")),
            (d("111.165"), d("116.13")),
        ]
    );
}

#[test]
fn the_fixture_really_does_contain_extended_hours_bars() {
    // Guards the guard. If the capture were ever regenerated pre-filtered to
    // regular hours, the test above would keep passing while proving nothing —
    // the session filter would have nothing left to exclude.
    let bars = load();
    let outside = bars
        .iter()
        .filter(|b| !common::session::is_us_regular_hours(b.ts_ns))
        .count();
    assert!(
        outside > 0,
        "fixture must include extended-hours bars or it cannot test the filter"
    );
}

#[test]
fn gaps_across_a_weekend_are_still_one_overnight_gap() {
    // 2026-08-21 -> 2026-09-02 is not a calendar night. Sessions are paired by
    // adjacency, not date arithmetic, because the stop was exposed across the
    // whole interval however long it was.
    let gaps = overnight_gaps(&sessions_from_bars(&load()));
    assert_eq!(gaps.len(), 5, "six sessions yield five gaps");
    // (104.51 - 120.625) / 120.625 * 100
    let across_the_break = gaps[2];
    assert!(
        across_the_break < d("-13"),
        "the multi-day break should show a large negative gap, got {across_the_break}"
    );
}
