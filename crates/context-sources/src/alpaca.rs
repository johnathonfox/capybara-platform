//! Alpaca: movers, snapshots, daily bars (one symbol, or many in one call),
//! news and the market's corporate actions from the data host; asset facts
//! and the active US equity list from the trading host (paper unless the
//! overlay says otherwise).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Duration;

use alpaca_rs_client::data::enums::{
    Adjustment, CorporateActionsType, DataFeed, MarketType, Sort, TimeFrame,
};
use alpaca_rs_client::data::models as am;
use alpaca_rs_client::data::requests::{
    BarsRequest, CorporateActionsRequest, LatestRequest, MarketMoversRequest, NewsRequest,
};
use alpaca_rs_client::data::{
    CorporateActionsClient, NewsClient, ScreenerClient, StockHistoricalDataClient,
};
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
    AssetListSource, AssetSource, CorporateActionsSource, DailyBarSource, FailureKind,
    MoversSource, MultiDailyBarSource, NewsSource, SnapshotSource, SourceError, SourceResult,
    Vendor,
};

/// The corporate-action types [`CorporateActionsSource`] asks for, in
/// [`CorporateActionKind::ALL`]'s order: the ten that reprice or retire a
/// symbol's shares, as the swing funnel's design names them. Vendor
/// vocabulary, not a knob. Cash dividends, name changes and rights
/// distributions are not asked for.
const CORPORATE_ACTION_TYPES: [CorporateActionsType; 10] = [
    CorporateActionsType::ReverseSplit,
    CorporateActionsType::ForwardSplit,
    CorporateActionsType::UnitSplit,
    CorporateActionsType::StockDividend,
    CorporateActionsType::SpinOff,
    CorporateActionsType::CashMerger,
    CorporateActionsType::StockMerger,
    CorporateActionsType::StockAndCashMerger,
    CorporateActionsType::Redemption,
    CorporateActionsType::WorthlessRemoval,
];

/// Corporate actions per page: the size slice 0 captured with, and the SDK's
/// own default for this endpoint. Six weeks of the whole market's ten types
/// was one page of 249.
const CORPORATE_ACTIONS_PAGE: u32 = 1000;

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
    corporate_actions: CorporateActionsClient,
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
            corporate_actions: CorporateActionsClient::with_base_url(creds(), data)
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

impl Alpaca {
    /// Snapshots from Alpaca's `overnight` feed: the 24/5 overnight session
    /// (20:00–04:00 ET, Sunday to Thursday nights), where the platform's
    /// feed has no trades. Its trades are thin; the caller decides how far
    /// to trust one. Same mapping as [`SnapshotSource::snapshots`].
    pub async fn overnight_snapshots(&self, symbols: &[String]) -> SourceResult<Vec<Snapshot>> {
        if symbols.is_empty() {
            return Ok(Vec::new());
        }
        self.pacer.slot().await;
        let mut req = LatestRequest::new(symbols);
        req.feed = Some(DataFeed::Overnight);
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
    /// [`news_until`](NewsSource::news_until) with the window closed now. It
    /// used to send the caller's `limit` as the page size, and the SDK
    /// follows every page, so the scan's `limit = 1` cost a request per
    /// article published in the window (F-45).
    async fn news(
        &self,
        symbol: &str,
        since: DateTime<Utc>,
        limit: u32,
    ) -> SourceResult<Vec<NewsItem>> {
        self.news_until(symbol, since, Utc::now(), limit).await
    }

    /// [`news_until_request`]'s one call, read by [`map_news_until`]. Pages
    /// hold [`NEWS_PAGE`] articles whatever `limit` is, so the SDK's walk
    /// over every page costs one request per [`NEWS_PAGE`] articles published
    /// in `[since, until]`.
    async fn news_until(
        &self,
        symbol: &str,
        since: DateTime<Utc>,
        until: DateTime<Utc>,
        limit: u32,
    ) -> SourceResult<Vec<NewsItem>> {
        let raw = self
            .all_news(&news_until_request(symbol, since, until))
            .await?;
        Ok(map_news_until(&raw, since, until, limit, self.text))
    }
}

/// Articles per page of a bounded news request: the vendor's largest
/// (`limit` is "1 to 50" on `GET /v1beta1/news`). The SDK follows every
/// `next_page_token`, so the page size sets how many requests one call
/// costs, never which articles it answers; the caller's `limit` is cut
/// after the walk.
const NEWS_PAGE: u32 = 50;

/// Requests beyond the first that a walk answering `articles` took. A full
/// last page may have cost one more, for an empty page: not counted.
fn extra_pages(articles: usize) -> usize {
    articles.div_ceil(NEWS_PAGE as usize).saturating_sub(1)
}

/// The request [`NewsSource::news_until`] sends: `start = since` and
/// `end = until` (both inclusive on the wire), [`NEWS_PAGE`] articles a
/// page, newest first.
fn news_until_request(symbol: &str, since: DateTime<Utc>, until: DateTime<Utc>) -> NewsRequest {
    let mut req = NewsRequest::for_symbols([symbol]);
    req.start = Some(since);
    req.end = Some(until);
    req.limit = Some(NEWS_PAGE);
    req.sort = Some(Sort::Desc);
    req
}

impl Alpaca {
    /// Every article `req` matches. The SDK walks the pages itself, unpaced,
    /// so the slots its extra pages used are taken after the walk: the next
    /// call waits as if each page had been its own.
    async fn all_news(&self, req: &NewsRequest) -> SourceResult<Vec<am::NewsArticle>> {
        self.pacer.slot().await;
        let raw = self.news.news(req).await.map_err(vendor_err)?;
        for _ in 0..extra_pages(raw.news.len()) {
            self.pacer.slot().await;
        }
        Ok(raw.news)
    }

    /// News about any of `symbols` published in `[since, until]`, newest
    /// first, at most `limit`: one request (and one pacer slot) for the whole
    /// set, where [`NewsSource::news_until`] asks per symbol. The index watch
    /// (DECISIONS 44) polls its thirty-odd names this way every two minutes.
    pub async fn news_for_symbols(
        &self,
        symbols: &[String],
        since: DateTime<Utc>,
        until: DateTime<Utc>,
        limit: u32,
    ) -> SourceResult<Vec<NewsItem>> {
        let raw = self
            .all_news(&news_many_request(symbols, since, until))
            .await?;
        Ok(map_news_until(&raw, since, until, limit, self.text))
    }
}

/// [`Alpaca::news_for_symbols`]'s request: [`news_until_request`]'s, for a
/// set of symbols.
fn news_many_request(
    symbols: &[String],
    since: DateTime<Utc>,
    until: DateTime<Utc>,
) -> NewsRequest {
    let mut req = NewsRequest::for_symbols(symbols.iter().map(String::as_str));
    req.start = Some(since);
    req.end = Some(until);
    req.limit = Some(NEWS_PAGE);
    req.sort = Some(Sort::Desc);
    req
}

/// A bounded news answer as [`NewsSource::news_until`] returns it: each
/// article mapped ([`map_news`]), only those published in `[since, until]`
/// kept (the request asks for exactly that; the result promises it whatever
/// the vendor sent), newest first, then the newest `limit`. The sort is
/// stable, so articles stamped alike keep the vendor's order.
pub fn map_news_until(
    raw: &[am::NewsArticle],
    since: DateTime<Utc>,
    until: DateTime<Utc>,
    limit: u32,
    limits: TextLimits,
) -> Vec<NewsItem> {
    let mut items: Vec<NewsItem> = raw
        .iter()
        .filter_map(|a| map_news(a, limits))
        .filter(|n| since <= n.published_at && n.published_at <= until)
        .collect();
    items.sort_by_key(|n| std::cmp::Reverse(n.published_at));
    items.truncate(limit as usize);
    items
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

impl CorporateActionsSource for Alpaca {
    /// `GET /v1/corporate-actions` for the whole market, in one pacer slot.
    /// The SDK follows every `next_page_token` and has no page cap of its
    /// own, so nothing here can stop at a page count; the processing-date
    /// window is what bounds the call, as `daily_bars`' start does (six weeks
    /// was one page of 249 in slice 0's capture).
    async fn corporate_actions(
        &self,
        from: NaiveDate,
        to: NaiveDate,
    ) -> SourceResult<Vec<CorporateAction>> {
        self.pacer.slot().await;
        let req = CorporateActionsRequest {
            types: Some(CORPORATE_ACTION_TYPES.to_vec()),
            start: Some(from),
            end: Some(to),
            limit: Some(CORPORATE_ACTIONS_PAGE),
            ..Default::default()
        };
        let raw = self
            .corporate_actions
            .corporate_actions(&req)
            .await
            .map_err(vendor_err)?;
        Ok(map_corporate_actions(&raw.corporate_actions))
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
        sentiment: None,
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

/// The whole answer of the corporate-actions endpoint, one
/// [`CorporateAction`] per action of the ten kinds, sorted by date, kind,
/// symbols and id so the output does not depend on the vendor's order.
///
/// Each kind is dated as [`CorporateAction::date`] says, and names its
/// symbols from the fields its model has: `symbol`, `source_symbol`,
/// `new_symbol`, `old_symbol`, `alternate_symbol` and `acquiree_symbol`,
/// never `acquirer_symbol`. The SDK's reverse split has no `new_symbol`, so
/// a reverse split that renames names only its old ticker (see below). A
/// merger carries its `acquirer_symbol` apart, as [`CorporateAction::acquirer`],
/// and a forward or reverse split its `old_rate` and `new_rate`, as
/// [`CorporateAction::rates`].
pub fn map_corporate_actions(raw: &am::CorporateActions) -> Vec<CorporateAction> {
    use CorporateActionKind as K;
    // Destructured in full, so an SDK that adds a group fails to compile
    // here rather than having it dropped unread.
    let am::CorporateActions {
        reverse_splits,
        forward_splits,
        unit_splits,
        stock_dividends,
        spin_offs,
        cash_mergers,
        stock_mergers,
        stock_and_cash_mergers,
        redemptions,
        worthless_removals,
        // Not among the ten the swing funnel's design names, so ignored
        // here, and never asked for by the adapter (always empty from it).
        cash_dividends: _,
        name_changes: _,
        rights_distributions: _,
    } = raw;
    let mut out = Vec::new();
    // A reverse split that also changes the ticker carries `new_symbol` on
    // the wire, but the SDK's model (alpaca-rs-client 0.4.2) has no such
    // field, so only the old ticker is named. Of the 23 in slice 0's market
    // page, 22 were OTC renames to a `D` suffix (`ABEPF` to `ABEPD`); one was
    // a listed rename, VTAK to VJET (ex 2026-10-05), and Alpaca lists no name
    // change for it either (paper-run `ca-renames`, 2026-10-23). The new
    // ticker is a known gap until the SDK's model carries `new_symbol`.
    out.extend(reverse_splits.iter().map(|a| CorporateAction {
        rates: Some(SplitRates {
            old_rate: a.old_rate,
            new_rate: a.new_rate,
        }),
        ..action(
            &a.id,
            K::ReverseSplit,
            a.ex_date,
            a.process_date,
            &[&a.symbol],
            None,
        )
    }));
    out.extend(forward_splits.iter().map(|a| CorporateAction {
        rates: Some(SplitRates {
            old_rate: a.old_rate,
            new_rate: a.new_rate,
        }),
        ..action(
            &a.id,
            K::ForwardSplit,
            a.ex_date,
            a.process_date,
            &[&a.symbol],
            None,
        )
    }));
    out.extend(unit_splits.iter().map(|a| {
        let named = [&a.old_symbol, &a.new_symbol, &a.alternate_symbol];
        action(
            &a.id,
            K::UnitSplit,
            a.effective_date,
            a.process_date,
            &named,
            None,
        )
    }));
    out.extend(stock_dividends.iter().map(|a| {
        action(
            &a.id,
            K::StockDividend,
            a.ex_date,
            a.process_date,
            &[&a.symbol],
            None,
        )
    }));
    out.extend(spin_offs.iter().map(|a| {
        let named = [&a.source_symbol, &a.new_symbol];
        action(&a.id, K::SpinOff, a.ex_date, a.process_date, &named, None)
    }));
    // A merger names its acquiree only: the acquirer's shares carry on. The
    // acquirer rides apart, so a reader can tell a fund reorganization (the
    // same symbol on both sides) from a takeover.
    out.extend(cash_mergers.iter().map(|a| {
        let named = [&a.acquiree_symbol];
        action(
            &a.id,
            K::CashMerger,
            a.effective_date,
            a.process_date,
            &named,
            a.acquirer_symbol.as_deref(),
        )
    }));
    out.extend(stock_mergers.iter().map(|a| {
        let named = [&a.acquiree_symbol];
        action(
            &a.id,
            K::StockMerger,
            a.effective_date,
            a.process_date,
            &named,
            Some(a.acquirer_symbol.as_str()),
        )
    }));
    out.extend(stock_and_cash_mergers.iter().map(|a| {
        let named = [&a.acquiree_symbol];
        action(
            &a.id,
            K::StockAndCashMerger,
            a.effective_date,
            a.process_date,
            &named,
            Some(a.acquirer_symbol.as_str()),
        )
    }));
    out.extend(redemptions.iter().map(|a| {
        let date = a.payable_date.unwrap_or(a.process_date);
        action(
            &a.id,
            K::Redemption,
            date,
            a.process_date,
            &[&a.symbol],
            None,
        )
    }));
    out.extend(worthless_removals.iter().map(|a| {
        action(
            &a.id,
            K::WorthlessRemoval,
            a.process_date,
            a.process_date,
            &[&a.symbol],
            None,
        )
    }));
    out.sort_by(|a, b| {
        (a.date, a.kind, &a.symbols, &a.id).cmp(&(b.date, b.kind, &b.symbols, &b.id))
    });
    out
}

/// One mapped action. `named` is every symbol it names, in any order and
/// possibly repeated or empty; the result keeps each non-empty one once,
/// sorted. `acquirer` is a merger's acquirer as sent (`None` for every
/// other kind); an empty one is kept as `None`. No split rates: a split's
/// caller sets them.
fn action(
    id: &str,
    kind: CorporateActionKind,
    date: NaiveDate,
    process_date: NaiveDate,
    named: &[&String],
    acquirer: Option<&str>,
) -> CorporateAction {
    let symbols: BTreeSet<&str> = named
        .iter()
        .map(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .collect();
    CorporateAction {
        id: id.to_string(),
        kind,
        date,
        process_date,
        symbols: symbols.into_iter().map(str::to_string).collect(),
        acquirer: acquirer.filter(|s| !s.is_empty()).map(str::to_string),
        rates: None,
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

    /// No redemption was processed in 2026 up to slice 0's capture, so there
    /// is no wire frame for one. These are SDK models built in code to cover
    /// the date rule: the payable date, else the processing date.
    #[test]
    fn a_redemption_is_dated_by_its_payable_date_else_its_processing_date() {
        let redemption = |id: &str, payable_date| am::Redemption {
            id: id.into(),
            symbol: "XYZ.PR".into(),
            cusip: "000000000".into(),
            rate: dec!(25),
            process_date: day(20),
            payable_date,
        };
        let raw = am::CorporateActions {
            redemptions: vec![redemption("b", Some(day(15))), redemption("a", None)],
            ..Default::default()
        };
        let mapped = map_corporate_actions(&raw);
        let rows: Vec<_> = mapped
            .iter()
            .map(|a| (a.id.as_str(), a.kind, a.date, a.process_date))
            .collect();
        assert_eq!(
            rows,
            [
                ("b", CorporateActionKind::Redemption, day(15), day(20)),
                ("a", CorporateActionKind::Redemption, day(20), day(20)),
            ]
        );
        assert!(mapped.iter().all(|a| a.symbols == ["XYZ.PR"]));
        assert!(mapped.iter().all(|a| a.acquirer.is_none()));
    }

    #[test]
    fn an_action_names_each_non_empty_symbol_once_in_order() {
        let (s, empty, w) = ("VACI".to_string(), String::new(), "VACI.WS".to_string());
        let a = action(
            "id",
            CorporateActionKind::UnitSplit,
            day(2),
            day(2),
            &[&w, &empty, &s, &w],
            None,
        );
        assert_eq!(a.symbols, ["VACI", "VACI.WS"]);
        assert_eq!(a.acquirer, None);
    }

    /// An acquirer is kept as sent, and an empty one reads as none (no
    /// captured frame has one; the rule is the same as for `named`).
    #[test]
    fn an_empty_acquirer_is_none() {
        let target = "TGT".to_string();
        let merger = |acquirer| {
            action(
                "id",
                CorporateActionKind::StockMerger,
                day(2),
                day(2),
                &[&target],
                acquirer,
            )
            .acquirer
        };
        assert_eq!(merger(Some("BUYR")), Some("BUYR".to_string()));
        assert_eq!(merger(Some("")), None);
        assert_eq!(merger(None), None);
    }

    /// The types the adapter asks for are the ten kinds, in order, under the
    /// vendor's own names, and each kind serializes as that name.
    #[test]
    fn the_requested_types_are_the_ten_kinds() {
        let asked = CORPORATE_ACTION_TYPES.map(|t| t.as_str());
        let kinds = CorporateActionKind::ALL.map(CorporateActionKind::as_str);
        assert_eq!(asked, kinds);
        for k in CorporateActionKind::ALL {
            assert_eq!(serde_json::to_value(k).unwrap(), k.as_str());
        }
    }

    /// The crate has no HTTP seam, so this pins the request as the SDK
    /// serializes it into the query string: both ends of the window, a
    /// page of the vendor's largest size whatever the caller's `limit`, and
    /// newest first.
    #[test]
    fn the_bounded_news_request_closes_the_window_at_until() {
        let since = Utc.with_ymd_and_hms(2026, 9, 28, 12, 30, 0).unwrap();
        let until = Utc.with_ymd_and_hms(2026, 10, 5, 12, 30, 0).unwrap();
        let req = news_until_request("CTVA", since, until);
        assert_eq!(
            serde_json::to_value(&req).unwrap(),
            serde_json::json!({
                "symbols": "CTVA",
                "start": "2026-09-28T12:30:00Z",
                "end": "2026-10-05T12:30:00Z",
                "limit": 50,
                "sort": "desc",
            })
        );
    }

    /// F-45. A stock with 120 articles in the week, on a server that pages by
    /// the `limit` it is sent: the scan's `limit = 1` took 120 requests, and
    /// now takes 3, with the next call held back for the extra two.
    #[tokio::test]
    async fn one_article_wanted_does_not_cost_a_request_per_article() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        const ARTICLES: usize = 120;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let served = Arc::new(AtomicUsize::new(0));
        let count = served.clone();
        let captured: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/alpaca/news_nvda.json")).unwrap();
        let now = Utc::now();
        tokio::spawn(async move {
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap();
                let line = String::from_utf8_lossy(&buf[..n]);
                let path = line.split(' ').nth(1).unwrap_or_default().to_string();
                let param = |k: &str| {
                    path.split(['?', '&'])
                        .find_map(|p| p.strip_prefix(&format!("{k}=")))
                        .and_then(|v| v.parse::<usize>().ok())
                };
                let (from, size) = (param("page_token").unwrap_or(0), param("limit").unwrap());
                let to = (from + size).min(ARTICLES);
                let news: Vec<_> = (from..to)
                    .map(|i| {
                        let mut a = captured["news"][0].clone();
                        let at = now - chrono::Duration::minutes(1 + i as i64);
                        a["id"] = serde_json::json!(i + 1);
                        a["created_at"] = serde_json::json!(at.to_rfc3339());
                        a["updated_at"] = a["created_at"].clone();
                        a
                    })
                    .collect();
                let next = (to < ARTICLES).then(|| to.to_string());
                let body = serde_json::json!({ "news": news, "next_page_token": next }).to_string();
                count.fetch_add(1, Ordering::SeqCst);
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                sock.write_all((head + &body).as_bytes()).await.unwrap();
            }
        });

        let gap = Duration::from_millis(80);
        let alpaca = Alpaca::new(&AlpacaConfig {
            key_id: "k".into(),
            secret_key: "s".into(),
            data_base_url: base.clone(),
            trading_base_url: base,
            feed: Feed::Sip,
            min_interval: gap,
            timeout: Duration::from_secs(5),
            connect_timeout: Duration::from_secs(5),
            text: TextLimits {
                headline_chars: 200,
                summary_chars: 200,
            },
        })
        .unwrap();
        let began = std::time::Instant::now();
        let got = alpaca
            .news("NVDA", now - chrono::Duration::days(7), 1)
            .await
            .unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(
            got[0].published_at.timestamp(),
            (now - chrono::Duration::minutes(1)).timestamp()
        );
        assert_eq!(served.load(Ordering::SeqCst), 3);
        assert!(
            began.elapsed() >= gap * 2,
            "two extra pages, two extra slots"
        );
    }

    #[test]
    fn a_walks_extra_pages_are_counted_from_what_it_answered() {
        let counts = [0, 1, 50, 51, 100, 120].map(extra_pages);
        assert_eq!(counts, [0, 0, 0, 1, 1, 2]);
    }

    #[test]
    fn the_many_symbol_news_request_joins_the_set() {
        let since = Utc.with_ymd_and_hms(2026, 11, 29, 12, 0, 0).unwrap();
        let until = Utc.with_ymd_and_hms(2026, 11, 29, 12, 2, 0).unwrap();
        let req = news_many_request(&["NVDA".to_string(), "SOXL".to_string()], since, until);
        assert_eq!(
            serde_json::to_value(&req).unwrap(),
            serde_json::json!({
                "symbols": "NVDA,SOXL",
                "start": "2026-11-29T12:00:00Z",
                "end": "2026-11-29T12:02:00Z",
                "limit": 50,
                "sort": "desc",
            })
        );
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
