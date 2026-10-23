//! Alpaca: movers, snapshots, daily bars (one symbol, or many in one call)
//! and news from the data host; asset facts and the active US equity list
//! from the trading host (paper unless the overlay says otherwise).

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use alpaca_rs_client::data::enums::{Adjustment, DataFeed, MarketType, Sort, TimeFrame};
use alpaca_rs_client::data::models as am;
use alpaca_rs_client::data::requests::{
    BarsRequest, LatestRequest, MarketMoversRequest, NewsRequest,
};
use alpaca_rs_client::data::{NewsClient, ScreenerClient, StockHistoricalDataClient};
use alpaca_rs_client::rest::{Credentials, HttpOptions};
use alpaca_rs_client::trading::enums::{AssetClass, AssetExchange, AssetStatus};
use alpaca_rs_client::trading::models::Asset;
use alpaca_rs_client::trading::requests::GetAssetsRequest;
use alpaca_rs_client::trading::TradingClient;
use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;

use crate::pace::Pacer;
use crate::text::{clean, clean_opt, TextLimits};
use crate::types::*;
use crate::{
    AssetListSource, AssetSource, DailyBarSource, FailureKind, MoversSource, MultiDailyBarSource,
    NewsSource, SnapshotSource, SourceError, SourceResult, Vendor,
};

/// Everything the Alpaca adapter needs; idea-scout fills it from env.
#[derive(Debug, Clone)]
pub struct AlpacaConfig {
    pub key_id: String,
    pub secret_key: String,
    pub data_base_url: String,
    pub trading_base_url: String,
    pub feed: Feed,
    pub min_interval: Duration,
    pub timeout: Duration,
    pub connect_timeout: Duration,
    pub text: TextLimits,
}

/// The equity data feed, mirroring the platform's `ALPACA_DATA_FEED`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Feed {
    Sip,
    Iex,
}

pub struct Alpaca {
    screener: ScreenerClient,
    stocks: StockHistoricalDataClient,
    news: NewsClient,
    trading: TradingClient,
    feed: DataFeed,
    pacer: Pacer,
    text: TextLimits,
}

impl Alpaca {
    pub fn new(cfg: &AlpacaConfig) -> SourceResult<Self> {
        let creds = || Credentials::Key {
            key_id: cfg.key_id.clone(),
            secret_key: cfg.secret_key.clone(),
        };
        let http = HttpOptions::default()
            .timeout(Some(cfg.timeout))
            .connect_timeout(Some(cfg.connect_timeout));
        let data = cfg.data_base_url.trim_end_matches('/');
        let build = |e: alpaca_rs_client::Error| {
            SourceError::new(Vendor::Alpaca, FailureKind::Malformed, None, e.to_string())
        };
        Ok(Self {
            screener: ScreenerClient::with_base_url(creds(), data)
                .and_then(|c| c.with_http_options(http.clone()))
                .map_err(build)?,
            stocks: StockHistoricalDataClient::with_base_url(creds(), data)
                .and_then(|c| c.with_http_options(http.clone()))
                .map_err(build)?,
            news: NewsClient::with_base_url(creds(), data)
                .and_then(|c| c.with_http_options(http.clone()))
                .map_err(build)?,
            trading: TradingClient::with_base_url(
                creds(),
                cfg.trading_base_url.trim_end_matches('/'),
            )
            .and_then(|c| c.with_http_options(http))
            .map_err(build)?,
            feed: match cfg.feed {
                Feed::Sip => DataFeed::Sip,
                Feed::Iex => DataFeed::Iex,
            },
            pacer: Pacer::new(cfg.min_interval),
            text: cfg.text,
        })
    }
}

fn vendor_err(e: alpaca_rs_client::Error) -> SourceError {
    use alpaca_rs_client::Error as E;
    match e {
        E::Api {
            status, message, ..
        } => SourceError::from_status(Vendor::Alpaca, status, message),
        E::Json(e) => SourceError::malformed(Vendor::Alpaca, e.to_string()),
        other => SourceError::new(
            Vendor::Alpaca,
            FailureKind::Upstream,
            None,
            other.to_string(),
        ),
    }
}

impl MoversSource for Alpaca {
    async fn movers(&self, top: u32) -> SourceResult<Movers> {
        self.pacer.slot().await;
        let raw = self
            .screener
            .movers(&MarketMoversRequest::new(MarketType::Stocks, top))
            .await
            .map_err(vendor_err)?;
        Ok(map_movers(&raw))
    }
}

impl SnapshotSource for Alpaca {
    async fn snapshots(&self, symbols: &[String]) -> SourceResult<Vec<Snapshot>> {
        if symbols.is_empty() {
            return Ok(Vec::new());
        }
        self.pacer.slot().await;
        let mut req = LatestRequest::new(symbols);
        req.feed = Some(self.feed);
        let raw = self.stocks.snapshots(&req).await.map_err(vendor_err)?;
        map_snapshots(&raw.snapshots)
    }
}

impl DailyBarSource for Alpaca {
    async fn daily_bars(&self, symbol: &str, limit: u32) -> SourceResult<Vec<DailyBar>> {
        self.symbol_daily_bars(symbol, limit, None).await
    }

    /// The same request as [`daily_bars`](DailyBarSource::daily_bars), ended
    /// at `until`'s last New York second and starting the same window before
    /// that.
    async fn daily_bars_until(
        &self,
        symbol: &str,
        limit: u32,
        until: NaiveDate,
    ) -> SourceResult<Vec<DailyBar>> {
        self.symbol_daily_bars(symbol, limit, Some(until)).await
    }
}

impl Alpaca {
    /// One symbol's daily bars, the request both [`DailyBarSource`] methods
    /// send. Without `until` it has no `end` and starts `bars_window(limit)`
    /// before now, read after the pacer's wait: field for field the request
    /// `daily_bars` sent before `daily_bars_until` existed. With `until` it
    /// ends at [`ny_end_of_day`]`(until)` and starts the same window before
    /// that, so a past session reads the bars it had.
    async fn symbol_daily_bars(
        &self,
        symbol: &str,
        limit: u32,
        until: Option<NaiveDate>,
    ) -> SourceResult<Vec<DailyBar>> {
        self.pacer.slot().await;
        let end = until.map(ny_end_of_day);
        let mut req = BarsRequest::new([symbol], TimeFrame::DAY);
        // A bounded window: the SDK follows every page, so the start date is
        // what keeps one call from pulling years of bars.
        req.start = Some(end.unwrap_or_else(Utc::now) - bars_window(limit));
        req.end = end;
        req.limit = Some(limit);
        // Split-adjusted, like Massive's `adjusted=true`: a split must not read as a
        // huge true range, and dividends must not shift history.
        req.adjustment = Some(Adjustment::Split);
        req.feed = Some(self.feed);
        req.sort = Some(Sort::Desc);
        let raw = self
            .stocks
            .bars_for_symbol(symbol, &req)
            .await
            .map_err(vendor_err)?;
        let mut bars = raw
            .bars
            .iter()
            .map(|b| map_bar(symbol, b))
            .collect::<SourceResult<Vec<_>>>()?;
        if let Some(until) = until {
            bars.retain(|b| b.session <= until);
        }
        Ok(newest_ascending(&mut bars, limit))
    }
}

impl MultiDailyBarSource for Alpaca {
    /// One pacer slot for the whole call. `GET /v2/stocks/bars` pages across
    /// symbols and the SDK follows every page, so 300 symbols' ~95 sessions
    /// are about three pages of its default 10,000 bars; the window from
    /// `start` to `end` is what bounds them.
    ///
    /// `limit` is deliberately NOT sent. On this endpoint it caps a page
    /// across all symbols, not bars per symbol (slice 0's capture with
    /// `limit=100` cut one page across CTVA and NVDA), so a per-symbol
    /// `limit` of 80 over 300 symbols would mean hundreds of pages. The
    /// newest `limit` per symbol is cut here instead.
    async fn daily_bars_many(
        &self,
        symbols: &[String],
        limit: u32,
        until: NaiveDate,
    ) -> SourceResult<BTreeMap<String, Vec<DailyBar>>> {
        if symbols.is_empty() {
            return Ok(BTreeMap::new());
        }
        self.pacer.slot().await;
        let end = ny_end_of_day(until);
        let mut req = BarsRequest::new(symbols, TimeFrame::DAY);
        req.start = Some(end - bars_window(limit));
        req.end = Some(end);
        // Split-adjusted, as `daily_bars`. A spin-off is not adjusted by it
        // (CTVA in slice 0's capture); that is the corporate-actions rule's job.
        req.adjustment = Some(Adjustment::Split);
        req.feed = Some(self.feed);
        req.sort = Some(Sort::Asc);
        let raw = self.stocks.bars(&req).await.map_err(vendor_err)?;
        Ok(map_bars_many(&raw.bars, limit, until))
    }
}

impl NewsSource for Alpaca {
    async fn news(
        &self,
        symbol: &str,
        since: DateTime<Utc>,
        limit: u32,
    ) -> SourceResult<Vec<NewsItem>> {
        self.pacer.slot().await;
        let mut req = NewsRequest::for_symbols([symbol]);
        req.start = Some(since);
        req.limit = Some(limit);
        req.sort = Some(Sort::Desc);
        let raw = self.news.news(&req).await.map_err(vendor_err)?;
        Ok(raw
            .news
            .iter()
            .filter_map(|a| map_news(a, self.text))
            .take(limit as usize)
            .collect())
    }
}

impl AssetSource for Alpaca {
    async fn asset(&self, symbol: &str) -> SourceResult<AssetInfo> {
        self.pacer.slot().await;
        let raw = self.trading.get_asset(symbol).await.map_err(vendor_err)?;
        Ok(map_asset(&raw))
    }
}

impl AssetListSource for Alpaca {
    async fn assets(&self) -> SourceResult<Vec<ListedAsset>> {
        self.pacer.slot().await;
        let req = GetAssetsRequest {
            status: Some(AssetStatus::Active),
            asset_class: Some(AssetClass::UsEquity),
            ..Default::default()
        };
        let raw = self.trading.get_assets(&req).await.map_err(vendor_err)?;
        Ok(raw.iter().map(map_listed_asset).collect())
    }
}

/// Calendar days that comfortably hold `limit` sessions (weekends, holidays).
pub(crate) fn bars_window(limit: u32) -> chrono::Duration {
    chrono::Duration::days(i64::from(limit) * 3 / 2 + 15)
}

/// Sort oldest-first and keep the newest `limit`.
pub(crate) fn newest_ascending(bars: &mut Vec<DailyBar>, limit: u32) -> Vec<DailyBar> {
    bars.sort_by_key(|b| b.session);
    bars.dedup_by_key(|b| b.session);
    let skip = bars.len().saturating_sub(limit as usize);
    bars.split_off(skip)
}

// ---------- pure mapping ----------

pub fn map_movers(raw: &am::Movers) -> Movers {
    let row = |m: &am::Mover| Mover {
        symbol: m.symbol.clone(),
        price: m.price,
        change: m.change,
        percent_change: m.percent_change,
    };
    Movers {
        gainers: raw.gainers.iter().map(row).collect(),
        losers: raw.losers.iter().map(row).collect(),
        as_of: raw.last_updated,
        vendor: Vendor::Alpaca,
    }
}

pub fn map_bar(symbol: &str, b: &am::Bar) -> SourceResult<DailyBar> {
    let bar = DailyBar {
        symbol: symbol.to_string(),
        session: crate::types::ny_date(b.timestamp),
        open: b.open,
        high: b.high,
        low: b.low,
        close: b.close,
        volume: b.volume,
        vwap: b.vwap,
        trades: b.trade_count,
    };
    crate::types::check_bar(Vendor::Alpaca, &bar)?;
    Ok(bar)
}

/// Multi-symbol daily bars, as the SDK merges them (each symbol's bars from
/// every page, in page order): per symbol, mapped, kept at or before
/// `until`, and cut to the newest `limit`, oldest first.
///
/// A symbol with any malformed bar is left out whole, and so is one with no
/// bars at or before `until`; the caller sees it as absent. Failing the call
/// instead would let one bad print cost every other symbol its bars, and
/// skipping just the bad bar would leave a hole that shifts every indicator
/// computed over the window. (This crate does not log; a caller that wants
/// the count compares the symbols asked for with the keys returned.)
pub fn map_bars_many(
    raw: &HashMap<String, Vec<am::Bar>>,
    limit: u32,
    until: NaiveDate,
) -> BTreeMap<String, Vec<DailyBar>> {
    raw.iter()
        .filter_map(|(symbol, bars)| {
            let mut mapped = bars
                .iter()
                .map(|b| map_bar(symbol, b))
                .collect::<SourceResult<Vec<_>>>()
                .ok()?;
            mapped.retain(|b| b.session <= until);
            let kept = newest_ascending(&mut mapped, limit);
            (!kept.is_empty()).then(|| (symbol.clone(), kept))
        })
        .collect()
}

/// Snapshots keyed by symbol, returned in symbol order so output is stable.
pub fn map_snapshots(
    raw: &std::collections::HashMap<String, am::Snapshot>,
) -> SourceResult<Vec<Snapshot>> {
    let mut symbols: Vec<&String> = raw.keys().collect();
    symbols.sort();
    symbols
        .into_iter()
        .map(|s| map_snapshot(s, &raw[s]))
        .collect()
}

pub fn map_snapshot(symbol: &str, s: &am::Snapshot) -> SourceResult<Snapshot> {
    let last_trade = s
        .latest_trade
        .as_ref()
        .filter(|t| t.price > Decimal::ZERO)
        .map(|t| TradeFacts {
            price: t.price,
            size: t.size,
            at: t.timestamp,
        });
    // A one-sided or crossed book (zero bid after hours, say) is not a quote
    // anyone can trade against; leave it out rather than report a spread.
    let quote = s
        .latest_quote
        .as_ref()
        .filter(|q| q.bid_price > Decimal::ZERO && q.ask_price >= q.bid_price)
        .map(|q| QuoteFacts {
            bid: q.bid_price,
            ask: q.ask_price,
            bid_size: q.bid_size,
            ask_size: q.ask_size,
            at: q.timestamp,
        });
    Ok(Snapshot {
        symbol: symbol.to_string(),
        last_trade,
        quote,
        daily: s
            .daily_bar
            .as_ref()
            .map(|b| map_bar(symbol, b))
            .transpose()?,
        prev_daily: s
            .prev_daily_bar
            .as_ref()
            .map(|b| map_bar(symbol, b))
            .transpose()?,
    })
}

pub fn map_news(a: &am::NewsArticle, limits: TextLimits) -> Option<NewsItem> {
    let headline = clean(&a.headline, limits.headline_chars);
    if headline.is_empty() {
        return None;
    }
    Some(NewsItem {
        vendor: Vendor::Alpaca,
        publisher: clean_opt(Some(&a.source), limits.headline_chars),
        headline,
        summary: clean_opt(a.summary.as_deref(), limits.summary_chars),
        url: a.url.clone().filter(|u| u.starts_with("https://")),
        published_at: a.created_at,
        symbols: a.symbols.clone(),
    })
}

/// One entry of the active US equity list.
pub fn map_listed_asset(a: &Asset) -> ListedAsset {
    ListedAsset {
        symbol: a.symbol.clone(),
        exchange: exchange_name(&a.exchange).to_string(),
        tradable: a.tradable,
        name: a.name.clone(),
        shortable: a.shortable,
        easy_to_borrow: a.easy_to_borrow,
    }
}

/// The venue as Alpaca spells it on the wire.
fn exchange_name(e: &AssetExchange) -> &str {
    match e {
        AssetExchange::AMEX => "AMEX",
        AssetExchange::ARCA => "ARCA",
        AssetExchange::BATS => "BATS",
        AssetExchange::NYSE => "NYSE",
        AssetExchange::NASDAQ => "NASDAQ",
        AssetExchange::NYSEARCA => "NYSEARCA",
        AssetExchange::NYSEAMERICAN => "NYSEAMERICAN",
        AssetExchange::OTC => "OTC",
        AssetExchange::CRYPTO => "CRYPTO",
        AssetExchange::Other(other) => other,
    }
}

pub fn map_asset(a: &Asset) -> AssetInfo {
    AssetInfo {
        symbol: a.symbol.clone(),
        active: matches!(a.status, AssetStatus::Active),
        tradable: a.tradable,
        us_equity: matches!(a.asset_class, AssetClass::UsEquity),
        shortable: a.shortable,
        easy_to_borrow: a.easy_to_borrow,
        fractionable: a.fractionable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use rust_decimal_macros::dec;

    fn day(d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 10, d).unwrap()
    }

    /// An SDK bar built in code to exercise the pure mapping; not a wire
    /// frame. Stamped at New York midnight (04:00Z in October), as Alpaca
    /// stamps daily bars.
    fn sdk_bar(d: u32, close: Decimal) -> am::Bar {
        am::Bar {
            timestamp: Utc.with_ymd_and_hms(2026, 10, d, 4, 0, 0).unwrap(),
            open: close,
            high: close + dec!(1),
            low: close - dec!(1),
            close,
            volume: dec!(1000),
            trade_count: Some(10),
            vwap: None,
        }
    }

    #[test]
    fn map_bars_many_leaves_out_a_symbol_with_a_malformed_bar() {
        let mut bad = sdk_bar(21, dec!(10));
        // A high below the close: `check_bar` refuses it.
        bad.high = dec!(9);
        let raw = HashMap::from([
            (
                "GOOD".to_string(),
                vec![sdk_bar(20, dec!(10)), sdk_bar(21, dec!(11))],
            ),
            ("BAD".to_string(), vec![sdk_bar(20, dec!(10)), bad]),
            ("NONE".to_string(), Vec::new()),
        ]);
        let out = map_bars_many(&raw, 80, day(22));
        assert_eq!(out.keys().map(String::as_str).collect::<Vec<_>>(), ["GOOD"]);
        assert_eq!(out["GOOD"].len(), 2);
    }

    #[test]
    fn map_bars_many_keeps_the_newest_limit_at_or_before_until() {
        // Sent newest first, as a descending page would: the output is
        // oldest first regardless.
        let raw = HashMap::from([(
            "X".to_string(),
            (19..=23).rev().map(|d| sdk_bar(d, dec!(10))).collect(),
        )]);
        let sessions = |until, limit| {
            map_bars_many(&raw, limit, until)
                .get("X")
                .map(|bars| bars.iter().map(|b| b.session).collect::<Vec<_>>())
        };
        assert_eq!(sessions(day(22), 2), Some(vec![day(21), day(22)]));
        assert_eq!(sessions(day(20), 80), Some(vec![day(19), day(20)]));
        assert_eq!(sessions(day(18), 80), None);
    }
}
