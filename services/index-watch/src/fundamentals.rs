//! The constituents' fundamentals (W11): Finnhub's basic financials mapped
//! to the few figures the daily brief reads. Each figure tries Finnhub's key
//! names in order; the whole numeric `metric` object goes along as `raw`, so
//! a key read wrong shows on `/watch/fundamentals?raw=SYM` and is fixed from
//! what was stored.

use std::str::FromStr;

use chrono::NaiveDate;
use contracts::watch::WatchFundamentals;
use rust_decimal::Decimal;
use serde_json::{Map, Value};

/// Finnhub's key names for each figure, first found wins.
pub const REVENUE_GROWTH_TTM_YOY: &[&str] = &["revenueGrowthTTMYoy"];
pub const REVENUE_GROWTH_QUARTERLY_YOY: &[&str] = &["revenueGrowthQuarterlyYoy"];
pub const GROSS_MARGIN_TTM: &[&str] = &["grossMarginTTM"];
pub const OPERATING_MARGIN_TTM: &[&str] = &["operatingMarginTTM"];
pub const NET_MARGIN_TTM: &[&str] = &["netProfitMarginTTM"];
pub const PE_TTM: &[&str] = &["peTTM", "peExclExtraTTM", "peBasicExclExtraTTM"];
pub const PS_TTM: &[&str] = &["psTTM"];
pub const FORWARD_PE: &[&str] = &["forwardPE"];
pub const FORWARD_PEG: &[&str] = &["forwardPEG"];

/// The first key present as a number, as a decimal (through its JSON text,
/// never a float).
fn pick(m: &Map<String, Value>, keys: &[&str]) -> Option<Decimal> {
    keys.iter().find_map(|k| {
        let v = m.get(*k)?;
        if !v.is_number() {
            return None;
        }
        Decimal::from_str(&v.to_string())
            .or_else(|_| Decimal::from_scientific(&v.to_string()))
            .ok()
    })
}

pub fn map(
    symbol: &str,
    as_of: NaiveDate,
    metric: Option<Map<String, Value>>,
) -> WatchFundamentals {
    let empty = Map::new();
    let m = metric.as_ref().unwrap_or(&empty);
    WatchFundamentals {
        symbol: symbol.into(),
        as_of: as_of.to_string(),
        revenue_growth_ttm_yoy: pick(m, REVENUE_GROWTH_TTM_YOY),
        revenue_growth_quarterly_yoy: pick(m, REVENUE_GROWTH_QUARTERLY_YOY),
        gross_margin_ttm: pick(m, GROSS_MARGIN_TTM),
        operating_margin_ttm: pick(m, OPERATING_MARGIN_TTM),
        net_margin_ttm: pick(m, NET_MARGIN_TTM),
        pe_ttm: pick(m, PE_TTM),
        ps_ttm: pick(m, PS_TTM),
        forward_pe: pick(m, FORWARD_PE),
        forward_peg: pick(m, FORWARD_PEG),
        raw: metric.map(Value::Object),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn d() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, 3).unwrap()
    }

    // Shape only (the fallback order); the key names themselves are tested
    // on the captured frame below.
    #[test]
    fn the_first_key_found_wins_and_numbers_stay_decimal() {
        let m = json!({
            "grossMarginTTM": 75.3,
            "peExclExtraTTM": 41.25,
            "revenueGrowthTTMYoy": 1.2e2,
        });
        let f = map("NVDA", d(), m.as_object().cloned());
        assert_eq!(f.gross_margin_ttm, Some(Decimal::from_str("75.3").unwrap()));
        assert_eq!(
            f.pe_ttm,
            Some(Decimal::from_str("41.25").unwrap()),
            "fallback key"
        );
        assert_eq!(f.revenue_growth_ttm_yoy, Some(Decimal::from(120)));
        assert_eq!(f.ps_ttm, None);
        assert!(f.raw.is_some());
    }

    // A captured frame (tests/fixtures/finnhub/PROVENANCE.md): every key
    // read is one Finnhub sends, and each figure is the frame's own.
    #[test]
    fn the_captured_nvda_frame_maps_every_figure() {
        let raw = include_str!("../tests/fixtures/finnhub/metric_nvda_2026-12-04.json");
        let m: Map<String, Value> = serde_json::from_str(raw).unwrap();
        let f = map("NVDA", d(), Some(m));
        let dec = |s: &str| Some(Decimal::from_str(s).unwrap());
        assert_eq!(f.revenue_growth_ttm_yoy, dec("93.33"));
        assert_eq!(f.revenue_growth_quarterly_yoy, dec("103.21"));
        assert_eq!(f.gross_margin_ttm, dec("74.92"));
        assert_eq!(f.operating_margin_ttm, dec("65.53"));
        assert_eq!(f.net_margin_ttm, dec("62.53"));
        assert_eq!(f.pe_ttm, dec("16.1607"));
        assert_eq!(f.ps_ttm, dec("10.1061"));
        assert_eq!(f.forward_pe, dec("14.47479"));
        assert_eq!(f.forward_peg, dec("0.2569"));
    }

    #[test]
    fn no_metrics_is_a_row_of_nothing() {
        let f = map("XYZ", d(), None);
        assert_eq!(f.as_of, "2026-12-03");
        assert!(f.gross_margin_ttm.is_none() && f.pe_ttm.is_none() && f.raw.is_none());
    }
}
