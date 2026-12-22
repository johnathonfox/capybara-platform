//! The stocks' fundamentals at the index weights (W11, operator 2026-11-30:
//! "there are no earnings, revenue, margin, or valuation metrics"), for the
//! daily brief only: they move quarterly and say little on a 1–5 day
//! horizon, so neither the sweep nor the rules read them.
//!
//! Growth and margins: weighted means over the names that have the figure.
//! Valuation: the index's P/E (and P/S) as a weighted harmonic mean,
//! Σw / Σ(w / ratio), over names with a positive ratio, the usual way an
//! index multiple is built (a loss-maker has no meaningful P/E and is
//! counted apart). Each figure carries its coverage: the share of the index
//! weight that has it.

use std::collections::BTreeMap;

use contracts::watch::WatchFundamentals;
use rust_decimal::Decimal;
use serde_json::{json, Value};

/// How many of the heaviest names are listed with their own figures.
const HEAVIEST: usize = 5;

fn pct(part: Decimal, whole: Decimal) -> Decimal {
    if whole.is_zero() {
        Decimal::ZERO
    } else {
        (part / whole * Decimal::ONE_HUNDRED).round_dp(1)
    }
}

/// A weighted mean over the names with the figure: `(mean, coverage %)`.
fn mean(
    rows: &[&WatchFundamentals],
    weights: &BTreeMap<String, Decimal>,
    total: Decimal,
    get: impl Fn(&WatchFundamentals) -> Option<Decimal>,
) -> Value {
    let (mut sum, mut w_sum) = (Decimal::ZERO, Decimal::ZERO);
    for r in rows {
        if let (Some(v), Some(w)) = (get(r), weights.get(&r.symbol)) {
            sum += v * w;
            w_sum += w;
        }
    }
    if w_sum.is_zero() {
        return Value::Null;
    }
    json!({ "value": (sum / w_sum).round_dp(1), "coverage_pct": pct(w_sum, total) })
}

/// A weighted harmonic mean over positive ratios, with the weight of the
/// names whose ratio is not positive (losses) apart.
fn multiple(
    rows: &[&WatchFundamentals],
    weights: &BTreeMap<String, Decimal>,
    total: Decimal,
    get: impl Fn(&WatchFundamentals) -> Option<Decimal>,
) -> Value {
    let (mut inv, mut w_sum, mut w_neg) = (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO);
    for r in rows {
        let (Some(v), Some(w)) = (get(r), weights.get(&r.symbol)) else {
            continue;
        };
        if v > Decimal::ZERO {
            inv += w / v;
            w_sum += w;
        } else {
            w_neg += w;
        }
    }
    if inv.is_zero() {
        return Value::Null;
    }
    json!({
        "value": (w_sum / inv).round_dp(1),
        "coverage_pct": pct(w_sum, total),
        "not_positive_weight_pct": pct(w_neg, total),
    })
}

/// The brief's section, or `None` with no rows for the index's names.
pub fn section(rows: &[WatchFundamentals], weights: &BTreeMap<String, Decimal>) -> Option<Value> {
    let total: Decimal = weights.values().copied().sum();
    let mine: Vec<&WatchFundamentals> = rows
        .iter()
        .filter(|r| weights.contains_key(&r.symbol))
        .collect();
    if mine.is_empty() || total.is_zero() {
        return None;
    }
    let mut heavy = mine.clone();
    heavy.sort_by(|a, b| {
        weights
            .get(&b.symbol)
            .cmp(&weights.get(&a.symbol))
            .then_with(|| a.symbol.cmp(&b.symbol))
    });
    let heaviest: Vec<Value> = heavy
        .iter()
        .take(HEAVIEST)
        .map(|r| {
            json!({
                "symbol": r.symbol,
                "weight_pct": weights.get(&r.symbol),
                "revenue_growth_ttm_yoy_pct": r.revenue_growth_ttm_yoy.map(|v| v.round_dp(1)),
                "gross_margin_ttm_pct": r.gross_margin_ttm.map(|v| v.round_dp(1)),
                "operating_margin_ttm_pct": r.operating_margin_ttm.map(|v| v.round_dp(1)),
                "pe_ttm": r.pe_ttm.map(|v| v.round_dp(1)),
            })
        })
        .collect();
    let as_of = mine
        .iter()
        .map(|r| r.as_of.as_str())
        .max()
        .unwrap_or_default();
    Some(json!({
        "as_of": as_of,
        "names": mine.len(),
        "revenue_growth_ttm_yoy_pct": mean(&mine, weights, total, |r| r.revenue_growth_ttm_yoy),
        "revenue_growth_quarterly_yoy_pct": mean(&mine, weights, total, |r| r.revenue_growth_quarterly_yoy),
        "gross_margin_ttm_pct": mean(&mine, weights, total, |r| r.gross_margin_ttm),
        "operating_margin_ttm_pct": mean(&mine, weights, total, |r| r.operating_margin_ttm),
        "net_margin_ttm_pct": mean(&mine, weights, total, |r| r.net_margin_ttm),
        "pe_ttm": multiple(&mine, weights, total, |r| r.pe_ttm),
        "ps_ttm": multiple(&mine, weights, total, |r| r.ps_ttm),
        "heaviest": heaviest,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn row(sym: &str, growth: Option<Decimal>, pe: Option<Decimal>) -> WatchFundamentals {
        WatchFundamentals {
            symbol: sym.into(),
            as_of: "2026-12-03".into(),
            revenue_growth_ttm_yoy: growth,
            revenue_growth_quarterly_yoy: None,
            gross_margin_ttm: None,
            operating_margin_ttm: None,
            net_margin_ttm: None,
            pe_ttm: pe,
            ps_ttm: None,
            forward_pe: None,
            forward_peg: None,
            raw: None,
        }
    }

    fn weights() -> BTreeMap<String, Decimal> {
        [("NVDA", dec!(60)), ("AMD", dec!(30)), ("INTC", dec!(10))]
            .into_iter()
            .map(|(s, w)| (s.to_string(), w))
            .collect()
    }

    #[test]
    fn growth_is_a_weighted_mean_with_its_coverage() {
        let rows = [
            row("NVDA", Some(dec!(50)), None),
            row("AMD", Some(dec!(20)), None),
            row("INTC", None, None),
            row("SOXL", Some(dec!(999)), None), // not a constituent
        ];
        let s = section(&rows, &weights()).unwrap();
        // (60 x 50 + 30 x 20) / 90 = 40.
        assert_eq!(s["revenue_growth_ttm_yoy_pct"]["value"], json!("40"));
        assert_eq!(
            s["revenue_growth_ttm_yoy_pct"]["coverage_pct"],
            json!("90.0")
        );
        assert_eq!(s["gross_margin_ttm_pct"], Value::Null);
        assert_eq!(s["names"], json!(3));
    }

    #[test]
    fn the_index_pe_is_harmonic_and_losses_count_apart() {
        let rows = [
            row("NVDA", None, Some(dec!(30))),
            row("AMD", None, Some(dec!(60))),
            row("INTC", None, Some(dec!(-12))),
        ];
        let s = section(&rows, &weights()).unwrap();
        // 90 / (60/30 + 30/60) = 90 / 2.5 = 36, not the arithmetic 40.
        assert_eq!(s["pe_ttm"]["value"], json!("36"));
        assert_eq!(s["pe_ttm"]["coverage_pct"], json!("90.0"));
        assert_eq!(s["pe_ttm"]["not_positive_weight_pct"], json!("10.0"));
    }

    #[test]
    fn the_heaviest_lead_and_nothing_is_none() {
        let rows = [row("AMD", None, None), row("NVDA", None, None)];
        let s = section(&rows, &weights()).unwrap();
        assert_eq!(s["heaviest"][0]["symbol"], json!("NVDA"));
        assert!(section(&[], &weights()).is_none());
        assert!(section(&[row("SOXL", None, None)], &weights()).is_none());
    }
}
