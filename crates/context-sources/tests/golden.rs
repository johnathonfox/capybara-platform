//! Golden tests: real vendor responses captured on 2026-10-01 (see
//! `fixtures/PROVENANCE.md`) decoded with each vendor client's own model
//! types, then mapped. This proves both halves against wire truth: the
//! client's models decode the real body (exactly, no f64), and our mapping
//! reads the right fields. Fixtures are never edited; the expected values below
//! are read off the captured files.

use std::collections::HashMap;
use std::str::FromStr;

use chrono::{NaiveDate, TimeZone, Utc};
use context_sources as cs;
use context_sources::{DailyBar, NewsItem, ReportTime, TextLimits, Vendor};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::de::DeserializeOwned;
use serde::Deserialize;

fn fixture<T: DeserializeOwned>(path: &str) -> T {
    let full = format!("{}/tests/fixtures/{path}", env!("CARGO_MANIFEST_DIR"));
    let bytes = std::fs::read(&full).unwrap_or_else(|e| panic!("read {full}: {e}"));
    serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("decode {path}: {e}"))
}

/// Massive wraps list results as `{"results": [...]}`; the client unwraps that
/// internally, so the test does the same.
#[derive(Deserialize)]
struct Results<T> {
    results: Vec<T>,
}

const LIMITS: TextLimits = TextLimits {
    headline_chars: 60,
    summary_chars: 100,
};

fn d(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).unwrap()
}

// ---------------- Alpaca ----------------

#[test]
fn alpaca_movers() {
    let raw: alpaca_rs_client::data::models::Movers = fixture("alpaca/movers.json");
    let m = cs::alpaca::map_movers(&raw);
    assert_eq!((m.gainers.len(), m.losers.len()), (20, 20));
    assert_eq!(m.gainers[0].symbol, "VEEAW");
    assert_eq!(m.gainers[0].price, dec!(0.034));
    assert_eq!(m.gainers[0].percent_change, dec!(155.64));
    let ctva = &m.losers[0];
    assert_eq!(
        (
            ctva.symbol.as_str(),
            ctva.price,
            ctva.change,
            ctva.percent_change
        ),
        ("CTVA", dec!(12.57), dec!(-65.08), dec!(-83.81))
    );
    assert_eq!(m.vendor, Vendor::Alpaca);
}

#[test]
fn alpaca_snapshots() {
    let raw: HashMap<String, alpaca_rs_client::data::models::Snapshot> =
        fixture("alpaca/snapshots.json");
    let snaps = cs::alpaca::map_snapshots(&raw).unwrap();
    assert_eq!(
        snaps.iter().map(|s| s.symbol.as_str()).collect::<Vec<_>>(),
        ["NVDA", "SOXL"]
    );
    let nvda = &snaps[0];
    assert_eq!(nvda.last_trade.as_ref().unwrap().price, dec!(231.492));
    let q = nvda.quote.as_ref().unwrap();
    assert_eq!((q.bid, q.ask), (dec!(231.47), dec!(231.5)));
    let daily = nvda.daily.as_ref().unwrap();
    assert_eq!(daily.session, d(2026, 10, 1));
    assert_eq!(
        (daily.open, daily.high, daily.low, daily.close),
        (dec!(229.975), dec!(232.285), dec!(228.16), dec!(230.86))
    );
    assert_eq!(daily.volume, dec!(100083158));
    assert_eq!(daily.vwap, Some(dec!(230.611077)));

    let soxl = &snaps[1];
    assert_eq!(soxl.last_trade.as_ref().unwrap().price, dec!(153.69));
    let prev = soxl.prev_daily.as_ref().unwrap();
    assert_eq!((prev.session, prev.close), (d(2026, 9, 30), dec!(147.86)));
}

#[test]
fn alpaca_daily_bars() {
    let raw: alpaca_rs_client::data::models::SymbolBarsResponse =
        fixture("alpaca/bars_1d_nvda.json");
    assert_eq!(raw.bars.len(), 80);
    let bars: Vec<DailyBar> = raw
        .bars
        .iter()
        .map(|b| cs::alpaca::map_bar("NVDA", b).unwrap())
        .collect();
    // Captured newest first; the session dates are New York dates.
    assert_eq!(bars[0].session, d(2026, 10, 1));
    assert_eq!(bars[79].session, d(2026, 6, 9));
    assert_eq!(bars[0].close, dec!(230.86));
    assert_eq!(bars[0].trades, Some(2_587_796));
    // No weekend sessions: daily bars land on trading days only.
    use chrono::Datelike;
    assert!(bars
        .iter()
        .all(|b| b.session.weekday().number_from_monday() <= 5));
}

#[test]
fn alpaca_news_is_cleaned_and_capped() {
    let raw: alpaca_rs_client::data::models::NewsResponse = fixture("alpaca/news_nvda.json");
    let items: Vec<NewsItem> = raw
        .news
        .iter()
        .filter_map(|a| cs::alpaca::map_news(a, LIMITS))
        .collect();
    assert_eq!(items.len(), 8);
    let first = &items[0];
    assert!(first
        .headline
        .starts_with("Trump Reportedly Says Government 'Might' Take a Stake"));
    assert!(first.headline.chars().count() <= LIMITS.headline_chars);
    assert_eq!(first.publisher.as_deref(), Some("benzinga"));
    assert_eq!(
        first.published_at,
        Utc.with_ymd_and_hms(2026, 10, 2, 1, 54, 21).unwrap()
    );
    assert!(first.symbols.iter().any(|s| s == "NVDA"));
    for n in &items {
        assert!(n.headline.chars().count() <= LIMITS.headline_chars);
        assert!(n
            .summary
            .as_ref()
            .is_none_or(|s| s.chars().count() <= LIMITS.summary_chars));
        assert!(!n.headline.contains('\n'));
    }
}

#[test]
fn alpaca_assets() {
    let nvda: alpaca_rs_client::trading::models::Asset = fixture("alpaca/asset_nvda.json");
    let soxl: alpaca_rs_client::trading::models::Asset = fixture("alpaca/asset_soxl.json");
    let a = cs::alpaca::map_asset(&nvda);
    assert_eq!(a.symbol, "NVDA");
    assert!(a.active && a.tradable && a.us_equity);
    assert_eq!(a.shortable, Some(true));
    // CLAUDE.md recorded SOXL as not shortable on 2026-08-02; the capture
    // says otherwise. Shortability is per asset and changes over time.
    assert_eq!(cs::alpaca::map_asset(&soxl).shortable, Some(true));
}

// ---------------- Massive ----------------

#[test]
fn massive_grouped_daily_keeps_every_valid_row_exactly() {
    let raw: Results<massive::models::aggs::GroupedDailyAgg> =
        fixture("massive/grouped_daily.json");
    assert_eq!(raw.results.len(), 12_583);
    let bars = cs::massive::map_grouped(&raw.results);
    assert_eq!(bars.len(), 12_583, "no row in the capture is malformed");
    assert!(bars.windows(2).all(|w| w[0].symbol <= w[1].symbol));
    assert!(bars.iter().all(|b| b.session == d(2026, 10, 1)));

    let nvda = bars.iter().find(|b| b.symbol == "NVDA").unwrap();
    assert_eq!(nvda.close, dec!(230.86));
    // Fractional-share volume survives exactly: this is why it is a Decimal.
    assert_eq!(nvda.volume, Decimal::from_str("98591999.144842").unwrap());
    assert_eq!(nvda.vwap, Some(dec!(230.6017)));
    let soxl = bars.iter().find(|b| b.symbol == "SOXL").unwrap();
    assert_eq!((soxl.open, soxl.close), (dec!(148.555), dec!(153.69)));
}

#[test]
fn massive_and_alpaca_agree_on_the_same_session() {
    let m: Results<massive::models::aggs::Agg> = fixture("massive/aggs_1d_nvda.json");
    let a: alpaca_rs_client::data::models::SymbolBarsResponse = fixture("alpaca/bars_1d_nvda.json");
    let mb = cs::massive::map_agg("NVDA", &m.results[0]).unwrap();
    let ab = cs::alpaca::map_bar("NVDA", &a.bars[0]).unwrap();
    assert_eq!(mb.session, ab.session);
    assert_eq!(
        (mb.open, mb.high, mb.low, mb.close),
        (ab.open, ab.high, ab.low, ab.close)
    );
}

#[test]
fn massive_daily_aggs() {
    let raw: Results<massive::models::aggs::Agg> = fixture("massive/aggs_1d_nvda.json");
    assert_eq!(raw.results.len(), 82);
    let mut bars: Vec<DailyBar> = raw
        .results
        .iter()
        .map(|a| cs::massive::map_agg("NVDA", a).unwrap())
        .collect();
    let oldest = bars.last().unwrap().clone();
    assert_eq!(oldest.session, d(2026, 6, 5));
    assert_eq!(oldest.close, dec!(205.1));
    assert_eq!(
        oldest.volume,
        Decimal::from_str("219655531.955688").unwrap()
    );
    // The adapter's post-processing: oldest first, newest `limit` kept.
    bars.sort_by_key(|b| b.session);
    assert!(bars.windows(2).all(|w| w[0].session < w[1].session));
}

#[test]
fn massive_news() {
    let raw: Results<massive::models::tickers::TickerNews> = fixture("massive/news_nvda.json");
    let items: Vec<NewsItem> = raw
        .results
        .iter()
        .filter_map(|n| cs::massive::map_news(n, LIMITS))
        .collect();
    assert_eq!(items.len(), 8);
    let first = &items[0];
    // 61 characters in the capture; the 60-character cap cuts the last one.
    assert_eq!(
        first.headline,
        "Tesla Is the Only Magnificent Seven Stock in the Red for 202"
    );
    assert_eq!(first.publisher.as_deref(), Some("The Motley Fool"));
    assert_eq!(
        first.published_at,
        Utc.with_ymd_and_hms(2026, 10, 2, 2, 37, 1).unwrap()
    );
    assert!(first.symbols.iter().any(|s| s == "NVDA"));
    assert!(items.iter().all(|n| n.vendor == Vendor::Massive));
}

// ---------------- Finnhub ----------------

#[test]
fn finnhub_earnings_calendar() {
    let raw: finnhub_client_rs::models::calendar::EarningsCalendar =
        fixture("finnhub/earnings_calendar.json");
    assert_eq!(raw.earnings_calendar.len(), 219);
    let events = cs::finnhub::map_earnings(&raw.earnings_calendar);
    assert_eq!(events.len(), 219);
    assert!(events
        .windows(2)
        .all(|w| (w[0].date, &w[0].symbol) <= (w[1].date, &w[1].symbol)));
    assert!(events
        .iter()
        .all(|e| e.date >= d(2026, 10, 2) && e.date <= d(2026, 10, 16)));
    // "hour": "" is unknown timing, not an error.
    assert!(events.iter().any(|e| e.time == ReportTime::Unknown));
    assert!(events.iter().any(|e| e.time == ReportTime::BeforeOpen));
    assert!(events.iter().any(|e| e.time == ReportTime::AfterClose));

    let cfg = events.iter().find(|e| e.symbol == "CFG").unwrap();
    assert_eq!(cfg.date, d(2026, 10, 16));
    assert_eq!(cfg.eps_estimate, Some(dec!(1.4016)));
    assert_eq!(cfg.revenue_estimate, Some(dec!(2359457970)));
    assert_eq!((cfg.fiscal_quarter, cfg.fiscal_year), (Some(3), Some(2026)));
}

#[test]
fn finnhub_company_news() {
    let raw: Vec<finnhub_client_rs::models::news::NewsArticle> =
        fixture("finnhub/company_news_nvda.json");
    assert_eq!(raw.len(), 249);
    let items: Vec<NewsItem> = raw
        .iter()
        .filter_map(|a| cs::finnhub::map_news(a, "NVDA", LIMITS))
        .collect();
    assert!(items.len() >= 240, "almost every row has a headline");
    let first = &items[0];
    assert!(first
        .headline
        .starts_with("These 3 Dividend Stocks Yield Less Than 10-Year"));
    assert_eq!(
        first.published_at,
        chrono::DateTime::from_timestamp(1_790_904_000, 0).unwrap()
    );
    assert_eq!(first.symbols, ["NVDA"]);
    assert_eq!(first.publisher.as_deref(), Some("Yahoo"));
}

#[test]
fn finnhub_profile_converts_millions() {
    let raw: finnhub_client_rs::models::stock::CompanyProfile =
        fixture("finnhub/profile_nvda.json");
    let p = cs::finnhub::map_profile("NVDA", &raw).unwrap();
    assert_eq!(p.name.as_deref(), Some("NVIDIA Corp"));
    assert_eq!(p.industry.as_deref(), Some("Semiconductors"));
    assert_eq!(p.ipo, Some(d(1999, 1, 22)));
    assert_eq!(p.shares_outstanding, Some(dec!(24200000000)));
    // 5563726.118953856 million, exactly: no float rounding on the way.
    assert_eq!(
        p.market_cap_usd,
        Some(Decimal::from_str("5563726118953.856000").unwrap())
    );
}

// ---------------- FRED ----------------

#[test]
fn fred_series() {
    for (series, newest_date, newest_value) in [
        ("DFF", d(2026, 9, 30), dec!(3.88)),
        ("DGS10", d(2026, 9, 30), dec!(5.29)),
        ("DGS2", d(2026, 9, 30), dec!(4.88)),
        ("VIXCLS", d(2026, 9, 30), dec!(16.34)),
        ("CPIAUCSL", d(2026, 8, 1), dec!(334.131)),
        ("UNRATE", d(2026, 8, 1), dec!(4.1)),
    ] {
        let raw: fred_client_rs::types::observation::Observations =
            fixture(&format!("fred/{series}.json"));
        let obs = cs::fred::map_observations(series, &raw).unwrap();
        assert_eq!(obs.len(), 30, "{series}");
        assert_eq!(obs[0].date, newest_date, "{series}");
        assert_eq!(obs[0].value, Some(newest_value), "{series}");
        assert!(
            obs.windows(2).all(|w| w[0].date > w[1].date),
            "{series} newest first"
        );
    }
}

#[test]
fn fred_missing_value_is_none_not_an_error() {
    let raw: fred_client_rs::types::observation::Observations = fixture("fred/DGS10.json");
    let obs = cs::fred::map_observations("DGS10", &raw).unwrap();
    // Labor Day: Treasury markets closed, FRED writes ".".
    let labor_day = obs.iter().find(|o| o.date == d(2026, 9, 7)).unwrap();
    assert_eq!(labor_day.value, None);
}
