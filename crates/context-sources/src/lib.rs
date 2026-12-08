//! Context sources for trade ideas (PLAN B3, DECISIONS 21).
//!
//! idea-scout gathers market, news, fundamentals and macro data about a symbol
//! before an agent committee ever sees it. A whole-market screen's reads live
//! here too: the broker's asset list with its shortability, many symbols'
//! daily bars in one call, and the market's corporate actions (F-44 D). This
//! crate is the only place that talks to the vendors for that, and it hands
//! back vendor-neutral types:
//!
//! - every price, size and ratio is a [`Decimal`] (CLAUDE.md principle 4). The
//!   vendor clients decode numbers from the raw JSON token text, never via
//!   `f64` (alpaca-rs-client 0.4, massive-rs 0.3, finnhub-client-rs 0.2; FRED
//!   sends strings);
//! - every free-text field from a news vendor is untrusted input. It is
//!   stripped of control characters and length-capped here
//!   ([`TextLimits`]); paraphrasing before a model reads it is agent-runner's
//!   job (CLAUDE.md legacy lessons);
//! - daily bars carry their New York session date, not a vendor timestamp,
//!   and can be read up to a past session (`until`) so a replay sees only
//!   the bars that session had; news can be read up to a past moment the
//!   same way ([`NewsSource::news_until`]);
//! - a corporate action carries the one date its kind is dated by, and
//!   every symbol its vendor model names except an acquirer (a reverse
//!   split that renames names only its old ticker: the SDK's model lacks
//!   the new one); a merger's acquirer rides apart, so a fund
//!   reorganization (acquirer == acquiree) can be told from a takeover.
//!
//! Each vendor module splits into a thin async adapter (one vendor-client call
//! per method, paced through [`common::rate::RateGate`]) and pure `map_*`
//! functions from the vendor's model types. The pure half is what the golden
//! tests under `tests/` exercise against captured real responses.
//!
//! Dependency boundary (enforced by `tests/boundary.rs`): only this crate may
//! depend on `massive-rs`, `finnhub-client-rs` or `fred-client-rs`, and only
//! the batch jobs idea-scout, universe-facts and the scanner on this crate.

pub mod alpaca;
pub mod edgar;
pub mod finnhub;
#[cfg(feature = "fixtures")]
pub mod fixtures;
pub mod fred;
pub mod massive;
mod pace;
pub mod symdir;
pub mod text;
pub mod types;

use std::collections::BTreeMap;
use std::future::Future;

use chrono::{DateTime, NaiveDate, Utc};

pub use text::TextLimits;
pub use types::*;

/// Which vendor a fact, or a failure, came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Vendor {
    Alpaca,
    Massive,
    Finnhub,
    Fred,
    /// SEC EDGAR (F-50 option B).
    Sec,
    /// Nasdaq Trader's symbol directory (F-50 option B).
    NasdaqTrader,
}

impl Vendor {
    pub fn as_str(self) -> &'static str {
        match self {
            Vendor::Alpaca => "alpaca",
            Vendor::Massive => "massive",
            Vendor::Finnhub => "finnhub",
            Vendor::Fred => "fred",
            Vendor::Sec => "sec",
            Vendor::NasdaqTrader => "nasdaqtrader",
        }
    }
}

/// What kind of failure, coarse enough for B4 to decide "skip this source"
/// vs "retry later" without parsing vendor messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// 401/403: the key is wrong, or the plan does not include this endpoint.
    /// Retrying will not help.
    Refused,
    /// 429.
    RateLimited,
    /// 404, or a symbol the vendor does not know.
    NotFound,
    /// Transport failure, timeout or 5xx.
    Upstream,
    /// The vendor answered, but the body did not decode or held values we
    /// refuse (a non-positive price, an unparseable date).
    Malformed,
}

/// A vendor call that did not produce data.
#[derive(Debug, Clone, PartialEq, thiserror::Error, serde::Serialize)]
#[error("{vendor:?} {kind:?}{}: {message}", status.map(|s| format!(" ({s})")).unwrap_or_default())]
pub struct SourceError {
    pub vendor: Vendor,
    pub kind: FailureKind,
    pub status: Option<u16>,
    /// Bounded excerpt of the vendor's message; never contains a key (the
    /// clients send keys as headers, or for FRED strip them from errors).
    pub message: String,
}

/// Longest vendor error message kept, in characters. A technical bound so an
/// HTML error page cannot fill a context row or a log line; not a business knob.
const ERROR_EXCERPT_CHARS: usize = 200;

impl SourceError {
    pub(crate) fn new(
        vendor: Vendor,
        kind: FailureKind,
        status: Option<u16>,
        message: impl AsRef<str>,
    ) -> Self {
        Self {
            vendor,
            kind,
            status,
            message: text::clean(message.as_ref(), ERROR_EXCERPT_CHARS),
        }
    }

    pub(crate) fn malformed(vendor: Vendor, message: impl AsRef<str>) -> Self {
        Self::new(vendor, FailureKind::Malformed, None, message)
    }

    /// Map an HTTP status to a kind. Shared by every adapter so a 403 means
    /// the same thing whichever vendor sent it.
    pub(crate) fn from_status(vendor: Vendor, status: u16, message: impl AsRef<str>) -> Self {
        let kind = match status {
            401 | 403 => FailureKind::Refused,
            404 => FailureKind::NotFound,
            429 => FailureKind::RateLimited,
            400..=499 => FailureKind::Malformed,
            _ => FailureKind::Upstream,
        };
        Self::new(vendor, kind, Some(status), message)
    }
}

pub type SourceResult<T> = Result<T, SourceError>;

// ---------- capability traits ----------
//
// One trait per kind of fact, so B4 can pick a vendor per fact (Alpaca for
// snapshots, Massive for the whole-market grouped bars, ...) and tests can
// substitute a fake for any one of them. `-> impl Future + Send` rather than
// `async fn` so callers can spawn the futures.

/// Top gainers and losers for the session.
pub trait MoversSource {
    fn movers(&self, top: u32) -> impl Future<Output = SourceResult<Movers>> + Send;
}

/// Latest trade, quote and daily bars for a set of symbols.
pub trait SnapshotSource {
    fn snapshots(
        &self,
        symbols: &[String],
    ) -> impl Future<Output = SourceResult<Vec<Snapshot>>> + Send;
}

/// Every listed US stock's latest state in one call (#228, the scanner's
/// whole-universe source).
pub trait AllTickersSnapshotSource {
    fn all_tickers(&self) -> impl Future<Output = SourceResult<Vec<MarketSnapshot>>> + Send;
}

/// The newest `limit` completed daily bars for one symbol, oldest first.
pub trait DailyBarSource {
    fn daily_bars(
        &self,
        symbol: &str,
        limit: u32,
    ) -> impl Future<Output = SourceResult<Vec<DailyBar>>> + Send;

    /// The newest `limit` completed daily bars at or before the New York
    /// session `until`, oldest first. Live, `until` is the session being
    /// scanned; replaying a past session, it keeps the later bars out, which
    /// [`daily_bars`](Self::daily_bars) cannot (it reads up to now).
    ///
    /// The default reads `daily_bars(symbol, limit)` and drops the bars after
    /// `until`, so it can return fewer than `limit` bars, or none for an
    /// `until` older than the newest `limit` sessions. A vendor overrides it
    /// with a real end bound on its request.
    fn daily_bars_until(
        &self,
        symbol: &str,
        limit: u32,
        until: NaiveDate,
    ) -> impl Future<Output = SourceResult<Vec<DailyBar>>> + Send {
        // Called here, not inside the block, so the block holds only this
        // `Send` future and not `&Self`: no `Sync` bound on implementors.
        let bars = self.daily_bars(symbol, limit);
        async move {
            let mut bars = bars.await?;
            bars.retain(|b| b.session <= until);
            Ok(bars)
        }
    }
}

/// Daily bars for many symbols in one paced call (F-44 D's swing funnel reads
/// its whole shortlist, and its benchmark, this way).
pub trait MultiDailyBarSource {
    /// Per symbol, the newest `limit` completed daily bars at or before the
    /// New York session `until`, oldest first. A symbol is absent when the
    /// vendor sent no bars for it, or sent a malformed bar for it.
    fn daily_bars_many(
        &self,
        symbols: &[String],
        limit: u32,
        until: NaiveDate,
    ) -> impl Future<Output = SourceResult<BTreeMap<String, Vec<DailyBar>>>> + Send;
}

/// One daily bar per listed US symbol for a whole session.
pub trait GroupedDailySource {
    fn grouped_daily(
        &self,
        session: NaiveDate,
    ) -> impl Future<Output = SourceResult<Vec<DailyBar>>> + Send;
}

/// News about one symbol published at or after `since`, newest first.
pub trait NewsSource {
    fn news(
        &self,
        symbol: &str,
        since: DateTime<Utc>,
        limit: u32,
    ) -> impl Future<Output = SourceResult<Vec<NewsItem>>> + Send;

    /// The newest `limit` items about `symbol` published in
    /// `[since, until]`, newest first. Replaying a past scan, `until` is the
    /// scan's own now, which keeps the news published after it out;
    /// [`news`](Self::news) reads up to the real now.
    ///
    /// The default reads `news(symbol, since, limit)` and drops the items
    /// published after `until`, so it can return fewer than `limit`, or none
    /// when the newest `limit` are all later. A vendor overrides it with a
    /// real end bound on its request.
    fn news_until(
        &self,
        symbol: &str,
        since: DateTime<Utc>,
        until: DateTime<Utc>,
        limit: u32,
    ) -> impl Future<Output = SourceResult<Vec<NewsItem>>> + Send {
        // Called here, not inside the block, as `daily_bars_until` does: no
        // `Sync` bound on implementors.
        let items = self.news(symbol, since, limit);
        async move {
            let mut items = items.await?;
            items.retain(|n| n.published_at <= until);
            Ok(items)
        }
    }
}

/// The broker's view of an asset: tradable, shortable, active.
pub trait AssetSource {
    fn asset(&self, symbol: &str) -> impl Future<Output = SourceResult<AssetInfo>> + Send;
}

/// Every active US equity the broker lists (#226's universe).
pub trait AssetListSource {
    fn assets(&self) -> impl Future<Output = SourceResult<Vec<ListedAsset>>> + Send;
}

/// Every active stock ticker in a vendor's reference list, with its type.
pub trait TickerListSource {
    fn tickers(&self) -> impl Future<Output = SourceResult<Vec<ListedTicker>>> + Send;
}

/// Reference facts for one ticker: size and industry.
pub trait TickerFactsSource {
    fn ticker_facts(&self, symbol: &str) -> impl Future<Output = SourceResult<TickerFacts>> + Send;
}

/// Corporate actions across the whole market (F-44 D's `corporate_action`
/// rule).
pub trait CorporateActionsSource {
    /// Every action of the ten [`CorporateActionKind`]s whose PROCESSING
    /// date falls in `[from, to]`, inclusive, sorted by date, kind, symbols
    /// and id. The endpoint selects by processing date, not by the action's
    /// own date ([`CorporateAction::date`]), and processing can trail that
    /// by up to 22 days and lead it by one (slice 0's captures), so a caller
    /// after actions dated in a window widens this one around it.
    fn corporate_actions(
        &self,
        from: NaiveDate,
        to: NaiveDate,
    ) -> impl Future<Output = SourceResult<Vec<CorporateAction>>> + Send;
}

/// Earnings announcements between two New York dates, inclusive.
pub trait EarningsSource {
    fn earnings(
        &self,
        from: NaiveDate,
        to: NaiveDate,
    ) -> impl Future<Output = SourceResult<Vec<EarningsEvent>>> + Send;
}

/// Company profile: name, industry, size.
pub trait ProfileSource {
    fn profile(&self, symbol: &str) -> impl Future<Output = SourceResult<CompanyProfile>> + Send;
}

/// The newest `limit` observations of one macro series, newest first.
pub trait MacroSource {
    fn observations(
        &self,
        series: &str,
        limit: u32,
    ) -> impl Future<Output = SourceResult<Vec<MacroObservation>>> + Send;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_mapping_is_shared() {
        let k = |s| SourceError::from_status(Vendor::Massive, s, "x").kind;
        assert_eq!(k(401), FailureKind::Refused);
        assert_eq!(k(403), FailureKind::Refused);
        assert_eq!(k(404), FailureKind::NotFound);
        assert_eq!(k(429), FailureKind::RateLimited);
        assert_eq!(k(422), FailureKind::Malformed);
        assert_eq!(k(502), FailureKind::Upstream);
    }

    #[test]
    fn error_messages_are_bounded() {
        let e = SourceError::new(
            Vendor::Fred,
            FailureKind::Upstream,
            None,
            "x".repeat(10_000),
        );
        assert_eq!(e.message.chars().count(), ERROR_EXCERPT_CHARS);
    }

    fn day(d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 10, d).unwrap()
    }

    fn bar(session: NaiveDate) -> DailyBar {
        let one = rust_decimal::Decimal::ONE;
        DailyBar {
            symbol: "X".into(),
            session,
            open: one,
            high: one,
            low: one,
            close: one,
            volume: one,
            vwap: None,
            trades: None,
        }
    }

    /// Serves the newest `limit` of its sessions whatever the date, like a
    /// vendor read with no end bound: it relies on the trait's default.
    struct NoEndBound(Vec<DailyBar>);

    impl DailyBarSource for NoEndBound {
        async fn daily_bars(&self, _symbol: &str, limit: u32) -> SourceResult<Vec<DailyBar>> {
            let skip = self.0.len().saturating_sub(limit as usize);
            Ok(self.0[skip..].to_vec())
        }
    }

    #[tokio::test]
    async fn the_default_until_drops_later_bars_and_can_return_fewer_than_asked() {
        let src = NoEndBound((19..=23).map(|d| bar(day(d))).collect());
        let sessions =
            |bars: Vec<DailyBar>| bars.into_iter().map(|b| b.session).collect::<Vec<_>>();

        // The session itself: exactly what `daily_bars` reads.
        let live = src.daily_bars_until("X", 3, day(23)).await.unwrap();
        assert_eq!(live, src.daily_bars("X", 3).await.unwrap());
        assert_eq!(sessions(live), [day(21), day(22), day(23)]);

        // A past session: later bars are dropped, not replaced by older ones,
        // so three asked for can come back as one.
        let past = src.daily_bars_until("X", 3, day(21)).await.unwrap();
        assert_eq!(sessions(past), [day(21)]);

        // Older than the newest `limit` sessions: nothing.
        let older = src.daily_bars_until("X", 2, day(20)).await.unwrap();
        assert!(older.is_empty());
    }

    fn at(hour: u32) -> DateTime<Utc> {
        use chrono::TimeZone;
        Utc.with_ymd_and_hms(2026, 10, 2, hour, 0, 0).unwrap()
    }

    fn article(hour: u32) -> NewsItem {
        NewsItem {
            vendor: Vendor::Alpaca,
            publisher: None,
            headline: format!("at {hour}"),
            summary: None,
            url: None,
            published_at: at(hour),
            symbols: vec!["X".into()],
            sentiment: None,
        }
    }

    /// Serves the newest `limit` of its items published at or after
    /// `since`, whatever the date, like a vendor read with no end bound: it
    /// relies on the trait's default `news_until`.
    struct NoNewsEnd(Vec<NewsItem>);

    impl NewsSource for NoNewsEnd {
        async fn news(
            &self,
            _symbol: &str,
            since: DateTime<Utc>,
            limit: u32,
        ) -> SourceResult<Vec<NewsItem>> {
            let mut items: Vec<NewsItem> = self
                .0
                .iter()
                .filter(|n| n.published_at >= since)
                .cloned()
                .collect();
            items.sort_by_key(|n| std::cmp::Reverse(n.published_at));
            items.truncate(limit as usize);
            Ok(items)
        }
    }

    #[tokio::test]
    async fn the_default_news_until_drops_later_items_and_can_return_fewer_than_asked() {
        let src = NoNewsEnd([9, 10, 11, 12].map(article).to_vec());
        let hours = |items: Vec<NewsItem>| {
            items
                .into_iter()
                .map(|n| n.published_at)
                .collect::<Vec<_>>()
        };

        // Up to the newest item: exactly what `news` reads.
        let all = src.news_until("X", at(9), at(12), 2).await.unwrap();
        assert_eq!(all, src.news("X", at(9), 2).await.unwrap());
        assert_eq!(hours(all), [at(12), at(11)]);

        // `until` is inclusive, and later items are dropped, not replaced
        // by earlier ones: two asked for come back as one.
        let past = src.news_until("X", at(9), at(11), 2).await.unwrap();
        assert_eq!(hours(past), [at(11)]);

        // The newest `limit` are all later: nothing.
        let none = src.news_until("X", at(9), at(10), 2).await.unwrap();
        assert!(none.is_empty());
    }

    #[test]
    fn errors_serialize_for_source_status() {
        let e = SourceError::from_status(Vendor::Finnhub, 403, "premium endpoint");
        let v = serde_json::to_value(&e).unwrap();
        assert_eq!(v["vendor"], "finnhub");
        assert_eq!(v["kind"], "refused");
        assert_eq!(v["status"], 403);
    }
}
