//! Massive (formerly Polygon): whole-market grouped daily bars, per-symbol
//! daily aggregates, ticker news, and reference data (the ticker list with
//! each ticker's type, and per-ticker size facts). On the operator's plan
//! aggregates are served `DELAYED`, which is fine for the post-close scan; the
//! reference endpoints answer on the same plan (paper-run
//! `massive-reference`, 2026-10-17).
//!
//! The whole-market snapshot (#228, [`AllTickersSnapshotSource`]) is the
//! scanner's, and on that plan it is 15 minutes delayed with no trades or
//! quotes: the scanner refuses it there. What its blocks hold, measured
//! 2026-10-19 against Alpaca (`docs/verification/2026-10-19-massive-snapshot.md`):
//! `day` is today's session (all zeros before the open; after the close its
//! `c` is Alpaca's daily close), `prev_day` the previous one, split-adjusted
//! to today's shares, and volumes are the whole day's.

use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use futures_util::{StreamExt, TryStreamExt};
use massive::models::aggs::{Agg, GroupedDailyAgg};
use massive::models::snapshot::TickerSnapshot;
use massive::models::tickers::{Ticker, TickerDetails, TickerNews};
use massive::{AggsApi, Client, ReferenceApi, SnapshotApi};
use rust_decimal::Decimal;

use crate::pace::Pacer;
use crate::text::{clean, clean_opt, TextLimits};
use crate::types::*;
use crate::{
    AllTickersSnapshotSource, DailyBarSource, FailureKind, GroupedDailySource, NewsSource,
    SourceError, SourceResult, TickerFactsSource, TickerListSource, Vendor,
};

/// Tickers per reference-list page: the endpoint's maximum, so the ~13k
/// active stocks take ~14 calls.
const TICKER_PAGE: usize = 1000;

#[derive(Debug, Clone)]
pub struct MassiveConfig {
    pub api_key: String,
    /// `None` for the vendor default host.
    pub base_url: Option<String>,
    pub min_interval: Duration,
    pub text: TextLimits,
}

pub struct Massive {
    client: Client,
    pacer: Pacer,
    text: TextLimits,
}

impl Massive {
    pub fn new(cfg: &MassiveConfig) -> SourceResult<Self> {
        let mut client = Client::new(cfg.api_key.clone()).map_err(|e| {
            SourceError::new(Vendor::Massive, FailureKind::Refused, None, e.to_string())
        })?;
        if let Some(base) = &cfg.base_url {
            client = client.with_base(base.trim_end_matches('/'));
        }
        Ok(Self {
            client,
            pacer: Pacer::new(cfg.min_interval),
            text: cfg.text,
        })
    }
}

fn vendor_err(e: massive::Error) -> SourceError {
    use massive::Error as E;
    match e {
        E::Http { status, body } => {
            SourceError::from_status(Vendor::Massive, status.as_u16(), body)
        }
        E::Auth(m) => SourceError::new(Vendor::Massive, FailureKind::Refused, None, m),
        E::Json(e) => SourceError::malformed(Vendor::Massive, e.to_string()),
        other => SourceError::new(
            Vendor::Massive,
            FailureKind::Upstream,
            None,
            other.to_string(),
        ),
    }
}

impl AllTickersSnapshotSource for Massive {
    /// One GET for the whole US stock market (13,285 tickers, 5.6 MB in
    /// 0.8 s after hours on 2026-10-19).
    async fn all_tickers(&self) -> SourceResult<Vec<MarketSnapshot>> {
        self.pacer.slot().await;
        let rows = self
            .client
            .get_snapshot_all("stocks", None, None, None)
            .await
            .map_err(vendor_err)?;
        Ok(rows.iter().filter_map(map_ticker_snapshot).collect())
    }
}

impl GroupedDailySource for Massive {
    async fn grouped_daily(&self, session: NaiveDate) -> SourceResult<Vec<DailyBar>> {
        self.pacer.slot().await;
        let date = session.format("%Y-%m-%d").to_string();
        let raw = self
            .client
            .get_grouped_daily_aggs(&date, Some(true), None, None, Some(false), None)
            .await
            .map_err(vendor_err)?;
        Ok(map_grouped(&raw))
    }
}

impl DailyBarSource for Massive {
    async fn daily_bars(&self, symbol: &str, limit: u32) -> SourceResult<Vec<DailyBar>> {
        self.symbol_daily_bars(symbol, limit, None).await
    }

    /// The same request as [`daily_bars`](DailyBarSource::daily_bars) with
    /// `to = until` and `from` the same window before it.
    async fn daily_bars_until(
        &self,
        symbol: &str,
        limit: u32,
        until: NaiveDate,
    ) -> SourceResult<Vec<DailyBar>> {
        self.symbol_daily_bars(symbol, limit, Some(until)).await
    }
}

impl Massive {
    /// One symbol's daily aggregates, the request both [`DailyBarSource`]
    /// methods send. Without `until`, `to` is today's UTC date read after the
    /// pacer's wait, exactly as `daily_bars` always sent it; with it, `to` is
    /// `until`, and a bar dated after `until` is dropped here as well. Either
    /// way `from` is `bars_window(limit)` before `to`.
    async fn symbol_daily_bars(
        &self,
        symbol: &str,
        limit: u32,
        until: Option<NaiveDate>,
    ) -> SourceResult<Vec<DailyBar>> {
        self.pacer.slot().await;
        let to = until.unwrap_or_else(|| Utc::now().date_naive());
        let from = to - crate::alpaca::bars_window(limit);
        let (from, to) = (from.to_string(), to.to_string());
        let raw = self
            .client
            .get_aggs(
                symbol,
                1,
                "day",
                &from,
                &to,
                Some(true),
                Some("desc"),
                Some(i64::from(limit)),
                None,
            )
            .await
            .map_err(vendor_err)?;
        let mut bars = raw
            .iter()
            .map(|a| map_agg(symbol, a))
            .collect::<SourceResult<Vec<_>>>()?;
        if let Some(until) = until {
            bars.retain(|b| b.session <= until);
        }
        Ok(crate::alpaca::newest_ascending(&mut bars, limit))
    }
}

impl NewsSource for Massive {
    async fn news(
        &self,
        symbol: &str,
        since: DateTime<Utc>,
        limit: u32,
    ) -> SourceResult<Vec<NewsItem>> {
        self.pacer.slot().await;
        let since = since.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        // The stream fetches pages lazily; `take` stops it after `limit`
        // articles, so no second page is requested.
        let raw: Vec<TickerNews> = self
            .client
            .list_ticker_news(
                Some(symbol),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(&since),
                Some(i64::from(limit)),
                Some("published_utc"),
                Some("desc"),
                None,
            )
            .take(limit as usize)
            .try_collect()
            .await
            .map_err(vendor_err)?;
        Ok(raw
            .iter()
            .filter_map(|n| map_news(n, symbol, self.text))
            .collect())
    }
}

impl TickerListSource for Massive {
    async fn tickers(&self) -> SourceResult<Vec<ListedTicker>> {
        // The stream fetches the next page only once the current one is read
        // out, so a slot taken before each page's first item paces the calls.
        let mut stream = self.client.list_tickers(
            None,
            None,
            None,
            None,
            None,
            None,
            Some("stocks"),
            None,
            None,
            None,
            None,
            Some(true),
            None,
            Some(TICKER_PAGE as i64),
            Some("ticker"),
            Some("asc"),
            None,
        );
        let mut out = Vec::new();
        let mut seen = 0usize;
        loop {
            if seen.is_multiple_of(TICKER_PAGE) {
                self.pacer.slot().await;
            }
            let Some(item) = stream.next().await else {
                break;
            };
            seen += 1;
            if let Some(t) = map_ticker(&item.map_err(vendor_err)?) {
                out.push(t);
            }
        }
        Ok(out)
    }
}

impl TickerFactsSource for Massive {
    async fn ticker_facts(&self, symbol: &str) -> SourceResult<TickerFacts> {
        self.pacer.slot().await;
        let raw = self
            .client
            .get_ticker_details(symbol, None, None)
            .await
            .map_err(vendor_err)?;
        map_ticker_details(&raw).ok_or_else(|| {
            SourceError::malformed(
                Vendor::Massive,
                format!("{symbol}: details without a ticker"),
            )
        })
    }
}

// ---------- pure mapping ----------

/// One ticker of the whole-market snapshot. A row without a ticker is
/// skipped. A trade, quote or session missing any of its parts is absent,
/// never filled in: the Starter plan sends no trade or quote at all.
pub fn map_ticker_snapshot(s: &TickerSnapshot) -> Option<MarketSnapshot> {
    let symbol = s.ticker.as_deref().filter(|t| !t.is_empty())?;
    let at = |ns: i64| {
        DateTime::<Utc>::from_timestamp(
            ns.div_euclid(1_000_000_000),
            ns.rem_euclid(1_000_000_000) as u32,
        )
    };
    let last_trade = s.last_trade.as_ref().and_then(|t| {
        Some(TradeFacts {
            price: t.price?,
            size: t.size?,
            at: at(t.sip_timestamp?)?,
        })
    });
    let quote = s.last_quote.as_ref().and_then(|q| {
        Some(QuoteFacts {
            bid: q.bid_price?,
            ask: q.ask_price?,
            bid_size: Decimal::from(q.bid_size?),
            ask_size: Decimal::from(q.ask_size?),
            at: at(q.sip_timestamp?)?,
        })
    });
    let session = |a: &Agg| {
        Some(SessionTotals {
            close: a.close?,
            volume: a.volume?,
        })
    };
    Some(MarketSnapshot {
        symbol: symbol.to_string(),
        last_trade,
        quote,
        day: s.day.as_ref().and_then(session),
        prev_day: s.prev_day.as_ref().and_then(session),
    })
}

/// One reference-list entry. An entry without a ticker is skipped: one broken
/// row in thirteen thousand must not cost the list.
pub fn map_ticker(t: &Ticker) -> Option<ListedTicker> {
    let symbol = t.ticker.as_deref().filter(|s| !s.is_empty())?;
    Some(ListedTicker {
        symbol: symbol.to_string(),
        security_type: t.type_.clone(),
        primary_exchange: t.primary_exchange.clone(),
    })
}

/// One ticker's details. Every fact is passed through as the vendor states it
/// or left `None`; a negative share count (never seen) reads as absent.
pub fn map_ticker_details(d: &TickerDetails) -> Option<TickerFacts> {
    let symbol = d.ticker.as_deref().filter(|s| !s.is_empty())?;
    let count = |n: Option<i64>| n.and_then(|n| u64::try_from(n).ok());
    Some(TickerFacts {
        symbol: symbol.to_string(),
        market: d.market.clone(),
        security_type: d.type_.clone(),
        market_cap_usd: d.market_cap,
        share_class_shares_outstanding: count(d.share_class_shares_outstanding),
        weighted_shares_outstanding: count(d.weighted_shares_outstanding),
        sic_code: d.sic_code.clone(),
    })
}

fn ms_to_utc(ms: i64) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp_millis(ms)
}

fn ohlcv(
    symbol: &str,
    t: Option<i64>,
    o: Option<Decimal>,
    h: Option<Decimal>,
    l: Option<Decimal>,
    c: Option<Decimal>,
    v: Option<Decimal>,
) -> Option<DailyBar> {
    Some(DailyBar {
        symbol: symbol.to_string(),
        session: ny_date(ms_to_utc(t?)?),
        open: o?,
        high: h?,
        low: l?,
        close: c?,
        volume: v?,
        vwap: None,
        trades: None,
    })
}

/// One per-symbol aggregate. A row missing a price or its timestamp is
/// malformed: an aggregate without them is not a bar.
pub fn map_agg(symbol: &str, a: &Agg) -> SourceResult<DailyBar> {
    let mut bar = ohlcv(
        symbol,
        a.timestamp,
        a.open,
        a.high,
        a.low,
        a.close,
        a.volume,
    )
    .ok_or_else(|| {
        SourceError::malformed(Vendor::Massive, format!("{symbol}: incomplete aggregate"))
    })?;
    bar.vwap = a.vwap;
    bar.trades = a.transactions.and_then(|n| u64::try_from(n).ok());
    check_bar(Vendor::Massive, &bar)?;
    Ok(bar)
}

/// The whole market for one session. Unlike [`map_agg`], a bad row is
/// skipped, not fatal: one broken ticker in twelve thousand must not cost
/// the scan its universe. Rows come back in symbol order.
pub fn map_grouped(rows: &[GroupedDailyAgg]) -> Vec<DailyBar> {
    let mut out: Vec<DailyBar> = rows
        .iter()
        .filter_map(|g| {
            let symbol = g.ticker.as_deref()?;
            let mut bar = ohlcv(
                symbol,
                g.timestamp,
                g.open,
                g.high,
                g.low,
                g.close,
                g.volume,
            )?;
            bar.vwap = g.vwap;
            bar.trades = g.transactions.and_then(|n| u64::try_from(n).ok());
            check_bar(Vendor::Massive, &bar).ok()?;
            Some(bar)
        })
        .collect();
    out.sort_by(|a, b| a.symbol.cmp(&b.symbol));
    out
}

/// One Massive article as a `NewsItem`, with the vendor's sentiment label for
/// `symbol` (the queried ticker) kept as a closed enum; the label's reasoning
/// prose is dropped here. An article names many tickers, each with its own
/// label; only the queried one's counts.
pub fn map_news(n: &TickerNews, symbol: &str, limits: TextLimits) -> Option<NewsItem> {
    let headline = clean(n.title.as_deref()?, limits.headline_chars);
    if headline.is_empty() {
        return None;
    }
    let published_at = DateTime::parse_from_rfc3339(n.published_utc.as_deref()?)
        .ok()?
        .with_timezone(&Utc);
    Some(NewsItem {
        vendor: Vendor::Massive,
        publisher: clean_opt(
            n.publisher.as_ref().and_then(|p| p.name.as_deref()),
            limits.headline_chars,
        ),
        headline,
        summary: clean_opt(n.description.as_deref(), limits.summary_chars),
        url: n.article_url.clone().filter(|u| u.starts_with("https://")),
        published_at,
        symbols: n.tickers.clone().unwrap_or_default(),
        sentiment: n
            .insights
            .iter()
            .flatten()
            .find(|i| i.ticker.as_deref() == Some(symbol))
            .and_then(|i| i.sentiment.as_deref())
            .and_then(NewsSentiment::parse),
    })
}
