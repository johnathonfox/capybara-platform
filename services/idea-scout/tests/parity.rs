//! Port parity: the Decimal screener against v1's Python screener.
//!
//! `parity/v1_signals_nvda.json` is v1's `mechanical_screener.py` run (by
//! `parity/gen_v1_signals.py`) on the captured NVDA daily bars for every
//! window from 55 to 80 bars, plus one synthetic series that trips the
//! states NVDA never hit (golden cross, volume breakout, RSI > 70, outside
//! the upper band). v1 computed in f64, so values match to a relative 1e-9;
//! booleans and the cross flag match exactly.

use std::str::FromStr;

use chrono::NaiveDate;
use context_sources::DailyBar;
use idea_scout::screener::{composite_score, compute_signals, SignalSet};
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use serde_json::Value;

fn read(path: &str) -> Value {
    let full = format!("{}/{path}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_slice(&std::fs::read(&full).unwrap()).unwrap()
}

/// Decimal from a JSON number's own text (never via f64).
fn dec(v: &Value) -> Decimal {
    let s = v.to_string();
    Decimal::from_str(&s)
        .or_else(|_| Decimal::from_scientific(&s))
        .unwrap()
}

fn bar(i: usize, o: &Value, h: &Value, l: &Value, c: &Value, v: &Value) -> DailyBar {
    DailyBar {
        symbol: "X".into(),
        session: NaiveDate::from_ymd_opt(2026, 1, 1).unwrap() + chrono::Days::new(i as u64),
        open: dec(o),
        high: dec(h),
        low: dec(l),
        close: dec(c),
        volume: dec(v),
        vwap: None,
        trades: None,
    }
}

fn nvda_bars() -> Vec<DailyBar> {
    let raw = read("../../crates/context-sources/tests/fixtures/alpaca/bars_1d_nvda.json");
    let mut bars: Vec<DailyBar> = raw["bars"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(i, b)| bar(i, &b["o"], &b["h"], &b["l"], &b["c"], &b["v"]))
        .collect();
    bars.reverse(); // captured newest first; the screener wants oldest first
    bars
}

fn close_enough(name: &str, ours: Option<Decimal>, v1: &Value, ctx: &str) {
    match (ours, v1.as_f64()) {
        (None, None) => {}
        (Some(o), Some(p)) => {
            let o = o.to_f64().unwrap();
            let tol = 1e-9 * p.abs().max(1.0);
            assert!((o - p).abs() <= tol, "{ctx} {name}: ours {o} v1 {p}");
        }
        (o, _) => panic!("{ctx} {name}: ours {o:?} v1 {v1}"),
    }
}

fn assert_parity(s: &SignalSet, v1: &Value, ctx: &str) {
    close_enough("rsi_14", s.rsi_14, &v1["rsi_14"], ctx);
    close_enough("macd_signal", s.macd_signal, &v1["macd_signal"], ctx);
    close_enough(
        "volume_ratio_20",
        s.volume_ratio_20,
        &v1["volume_ratio_20"],
        ctx,
    );
    close_enough("gap_pct", s.gap_pct, &v1["gap_pct"], ctx);
    close_enough(
        "range_position_20",
        s.range_position_20,
        &v1["range_position_20"],
        ctx,
    );
    close_enough("atr_14_pct", s.atr_14_pct, &v1["atr_14_pct"], ctx);
    close_enough(
        "bollinger_position",
        s.bollinger_position,
        &v1["bollinger_position"],
        ctx,
    );
    close_enough("stochastic_k", s.stochastic_k, &v1["stochastic_k"], ctx);
    assert_eq!(
        s.sma_cross.map(i64::from),
        v1["sma_cross"].as_i64(),
        "{ctx} sma_cross"
    );
    assert_eq!(
        s.volume_breakout,
        v1["volume_breakout"].as_bool().unwrap(),
        "{ctx} breakout"
    );
    assert_eq!(
        s.insufficient_history,
        v1["insufficient_history"].as_bool().unwrap(),
        "{ctx}"
    );
    close_enough(
        "composite",
        Some(composite_score(s, Decimal::ZERO)),
        &v1["composite_at_change_0"],
        ctx,
    );
}

#[test]
fn nvda_every_window_matches_v1() {
    let expected = read("tests/parity/v1_signals_nvda.json");
    let bars = nvda_bars();
    assert_eq!(bars.len(), 80);
    let cases = expected["nvda"].as_array().unwrap();
    assert_eq!(cases.len(), 26);
    for case in cases {
        let n = case["bars"].as_u64().unwrap() as usize;
        assert_parity(&compute_signals(&bars[..n]), case, &format!("nvda[..{n}]"));
    }
}

#[test]
fn synthetic_rally_matches_v1() {
    let expected = read("tests/parity/v1_signals_nvda.json");
    let synth = &expected["synthetic"];
    let bars: Vec<DailyBar> = synth["bars"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(i, b)| {
            bar(
                i,
                &b["open"],
                &b["high"],
                &b["low"],
                &b["close"],
                &b["volume"],
            )
        })
        .collect();
    let s = compute_signals(&bars);
    // The point of this series: the states NVDA never reached.
    assert_eq!(s.sma_cross, Some(1));
    assert!(s.volume_breakout);
    assert_parity(&s, &synth["signals"], "synthetic");
}
