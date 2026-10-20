//! The captured 2026-10-01 responses (`tests/fixtures/`), decoded and mapped
//! to this crate's types. For downstream tests only (feature `fixtures`), so
//! no other crate needs a vendor client to replay real data.

use std::collections::HashMap;

use serde::de::DeserializeOwned;
use serde::Deserialize;

use crate::text::TextLimits;
use crate::types::*;
use crate::SourceResult;

fn load<T: DeserializeOwned>(path: &str) -> T {
    let full = format!("{}/tests/fixtures/{path}", env!("CARGO_MANIFEST_DIR"));
    let bytes = std::fs::read(&full).unwrap_or_else(|e| panic!("read {full}: {e}"));
    serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("decode {path}: {e}"))
}

#[derive(Deserialize)]
struct Results<T> {
    results: Vec<T>,
}

/// One of the three captured Massive whole-market snapshot bodies
/// (2026-10-19, Starter plan): `"premarket"`, `"after_close"` or
/// `"split_exdate"`.
pub fn market_snapshot(which: &str) -> Vec<MarketSnapshot> {
    #[derive(Deserialize)]
    struct Tickers {
        tickers: Vec<massive::models::snapshot::TickerSnapshot>,
    }
    let raw: Tickers = load(&format!("massive/snapshot_{which}_2026-10-19.json"));
    raw.tickers
        .iter()
        .filter_map(crate::massive::map_ticker_snapshot)
        .collect()
}

/// Massive grouped daily for 2026-10-01: the whole US market.
pub fn grouped_daily() -> Vec<DailyBar> {
    let raw: Results<massive::models::aggs::GroupedDailyAgg> = load("massive/grouped_daily.json");
    crate::massive::map_grouped(&raw.results)
}

pub fn movers() -> Movers {
    crate::alpaca::map_movers(&load("alpaca/movers.json"))
}

/// Alpaca's 80 NVDA daily bars, oldest first.
pub fn nvda_daily_bars() -> Vec<DailyBar> {
    let raw: alpaca_rs_client::data::models::SymbolBarsResponse = load("alpaca/bars_1d_nvda.json");
    let mut bars: Vec<DailyBar> = raw
        .bars
        .iter()
        .map(|b| crate::alpaca::map_bar("NVDA", b).expect("captured bar is valid"))
        .collect();
    bars.reverse();
    bars
}

/// NVDA and SOXL snapshots.
pub fn snapshots() -> Vec<Snapshot> {
    let raw: HashMap<String, alpaca_rs_client::data::models::Snapshot> =
        load("alpaca/snapshots.json");
    crate::alpaca::map_snapshots(&raw).expect("captured snapshots are valid")
}

/// `NVDA` or `SOXL` from the paper trading host.
pub fn asset(symbol: &str) -> AssetInfo {
    let raw: alpaca_rs_client::trading::models::Asset = load(&format!(
        "alpaca/asset_{}.json",
        symbol.to_ascii_lowercase()
    ));
    crate::alpaca::map_asset(&raw)
}

/// Finnhub's earnings calendar, 2026-10-02 to 2026-10-16.
pub fn earnings_calendar() -> Vec<EarningsEvent> {
    let raw: finnhub_client_rs::models::calendar::EarningsCalendar =
        load("finnhub/earnings_calendar.json");
    crate::finnhub::map_earnings(&raw.earnings_calendar)
}

pub fn nvda_news(limits: TextLimits) -> Vec<NewsItem> {
    let raw: alpaca_rs_client::data::models::NewsResponse = load("alpaca/news_nvda.json");
    raw.news
        .iter()
        .filter_map(|a| crate::alpaca::map_news(a, limits))
        .collect()
}

pub fn nvda_profile() -> SourceResult<CompanyProfile> {
    let raw: finnhub_client_rs::models::stock::CompanyProfile = load("finnhub/profile_nvda.json");
    crate::finnhub::map_profile("NVDA", &raw)
}

/// One of DFF, DGS10, DGS2, VIXCLS, CPIAUCSL, UNRATE.
pub fn fred(series: &str) -> SourceResult<Vec<MacroObservation>> {
    let raw: fred_client_rs::types::observation::Observations =
        load(&format!("fred/{series}.json"));
    crate::fred::map_observations(series, &raw)
}
