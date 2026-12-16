//! Finnhub: the earnings calendar (for the earnings blackout), company news
//! and the company profile.

use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use finnhub_client_rs::models::calendar::EarningsEvent as FhEarnings;
use finnhub_client_rs::models::news::NewsArticle;
use finnhub_client_rs::models::stock::CompanyProfile as FhProfile;
use finnhub_client_rs::{ClientConfig, FinnhubClient};
use rust_decimal::Decimal;

use crate::pace::Pacer;
use crate::text::{clean, clean_opt, TextLimits};
use crate::types::*;
use crate::{
    EarningsSource, FailureKind, NewsSource, ProfileSource, SourceError, SourceResult, Vendor,
};

#[derive(Debug, Clone)]
pub struct FinnhubConfig {
    pub api_key: String,
    /// `None` for the vendor default host.
    pub base_url: Option<String>,
    pub min_interval: Duration,
    pub text: TextLimits,
}

pub struct Finnhub {
    client: FinnhubClient,
    pacer: Pacer,
    text: TextLimits,
    /// For the one call the client crate has no form of: the calendar for
    /// one symbol (`earnings_for`). Same host, same header auth.
    http: reqwest::Client,
    base: String,
    key: String,
}

impl Finnhub {
    pub fn new(cfg: &FinnhubConfig) -> Self {
        let mut conf = ClientConfig::default();
        if let Some(base) = &cfg.base_url {
            conf = conf.with_base_url(base.trim_end_matches('/'));
        }
        Self {
            // Header auth (the client's default): the key never sits in a URL.
            client: FinnhubClient::with_config(cfg.api_key.clone(), conf),
            pacer: Pacer::new(cfg.min_interval),
            text: cfg.text,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .unwrap_or_default(),
            base: cfg
                .base_url
                .as_deref()
                .unwrap_or("https://finnhub.io/api/v1")
                .trim_end_matches('/')
                .to_string(),
            key: cfg.api_key.clone(),
        }
    }

    /// One symbol's earnings calendar, `from..=to` (operator 2026-12-16:
    /// per-stock earnings). Finnhub's `/calendar/earnings?symbol=`, which the
    /// client crate does not offer. On the current plan it answers about a
    /// month back and every scheduled report ahead (paper-run
    /// `finnhub-earnings-probe`, 2026-12-16: NVDA 2026-11-17 and 2027-02-23).
    pub async fn earnings_for(
        &self,
        symbol: &str,
        from: NaiveDate,
        to: NaiveDate,
    ) -> SourceResult<Vec<EarningsEvent>> {
        self.pacer.slot().await;
        let resp = self
            .http
            .get(format!("{}/calendar/earnings", self.base))
            .header("X-Finnhub-Token", &self.key)
            .query(&[
                ("symbol", symbol),
                ("from", &from.to_string()),
                ("to", &to.to_string()),
            ])
            .send()
            .await
            .map_err(|e| {
                SourceError::new(Vendor::Finnhub, FailureKind::Upstream, None, e.to_string())
            })?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(|e| {
            SourceError::new(Vendor::Finnhub, FailureKind::Upstream, None, e.to_string())
        })?;
        if status != 200 {
            return Err(SourceError::from_status(
                Vendor::Finnhub,
                status,
                String::from_utf8_lossy(&body),
            ));
        }
        map_symbol_calendar(&body, symbol)
    }

    /// One symbol's EPS, actual against estimate, by fiscal quarter
    /// (`/stock/earnings`; the last four on the current plan).
    pub async fn eps_surprises(&self, symbol: &str) -> SourceResult<Vec<EpsSurprise>> {
        self.pacer.slot().await;
        let raw = self
            .client
            .stock()
            .eps_surprises(symbol)
            .await
            .map_err(vendor_err)?;
        Ok(map_eps_surprises(&raw, symbol))
    }
}

/// One fiscal quarter's EPS, actual against estimate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpsSurprise {
    pub symbol: String,
    pub fiscal_year: i64,
    pub fiscal_quarter: i64,
    /// The calendar quarter Finnhub files it under, not the report date.
    pub period: NaiveDate,
    pub estimate: Option<Decimal>,
    pub actual: Option<Decimal>,
}

/// A symbol calendar body: the shared mapping, keeping only `symbol`'s rows
/// (a vendor that ignored the filter must not file other names under it).
pub fn map_symbol_calendar(body: &[u8], symbol: &str) -> SourceResult<Vec<EarningsEvent>> {
    let cal: finnhub_client_rs::models::calendar::EarningsCalendar = serde_json::from_slice(body)
        .map_err(|e| {
        SourceError::malformed(Vendor::Finnhub, format!("symbol calendar: {e}"))
    })?;
    Ok(map_earnings(&cal.earnings_calendar)
        .into_iter()
        .filter(|e| e.symbol == symbol)
        .collect())
}

/// EPS surprise rows: a row without a year, quarter in 1..=4 or a
/// parseable period is dropped, and so is one filed under another symbol.
pub fn map_eps_surprises(
    raw: &[finnhub_client_rs::models::stock::EpsSurprise],
    symbol: &str,
) -> Vec<EpsSurprise> {
    raw.iter()
        .filter(|r| r.symbol.as_deref().is_none_or(|s| s == symbol))
        .filter_map(|r| {
            Some(EpsSurprise {
                symbol: symbol.to_string(),
                fiscal_year: r.year?,
                fiscal_quarter: r.quarter.filter(|q| (1..=4).contains(q))?,
                period: NaiveDate::parse_from_str(r.period.as_deref()?, "%Y-%m-%d").ok()?,
                estimate: r.estimate,
                actual: r.actual,
            })
        })
        .collect()
}

fn vendor_err(e: finnhub_client_rs::Error) -> SourceError {
    use finnhub_client_rs::Error as E;
    let v = Vendor::Finnhub;
    match e {
        E::RateLimitExceeded { .. } => {
            SourceError::new(v, FailureKind::RateLimited, Some(429), e.to_string())
        }
        E::Unauthorized => SourceError::new(v, FailureKind::Refused, None, e.to_string()),
        E::NotFound => SourceError::new(v, FailureKind::NotFound, Some(404), e.to_string()),
        E::Api { status, message } => SourceError::from_status(v, status, message),
        E::Decode(e) => SourceError::malformed(v, e.to_string()),
        other => SourceError::new(v, FailureKind::Upstream, None, other.to_string()),
    }
}

/// The most rows Finnhub's earnings calendar answers for one request. It
/// lists the latest dates first and drops the rest without saying so, so a
/// full page has lost the window's EARLIEST dates, the ones an earnings
/// blackout needs most. A vendor fact, not configuration: ETF look-through
/// S1 (paper-run run 40211726793, 2026-10-25) asked for 2026-10-26 to 11-24
/// whole and in halves; all three answered exactly 1,500 rows, and the whole
/// window lost 1,497 (symbol, date) pairs from early November that the
/// halves listed. The 14-day lookahead was capped too.
pub const CALENDAR_ROW_CAP: usize = 1500;

/// Every row of `from..=to`, however many: a window that answers a full page
/// (`cap` rows or more) is split in two and each half asked again, until
/// every window answers under the cap. The windows never overlap, so no row
/// is counted twice. A single day that still fills a page cannot be made
/// complete, and is an error rather than a short calendar.
async fn uncapped<T, F, Fut>(
    from: NaiveDate,
    to: NaiveDate,
    cap: usize,
    mut fetch: F,
) -> SourceResult<Vec<T>>
where
    F: FnMut(NaiveDate, NaiveDate) -> Fut,
    Fut: std::future::Future<Output = SourceResult<Vec<T>>>,
{
    let mut rows = Vec::new();
    let mut todo = vec![(from, to)];
    while let Some((a, b)) = todo.pop() {
        let page = fetch(a, b).await?;
        if page.len() < cap {
            rows.extend(page);
            continue;
        }
        if a >= b {
            return Err(SourceError::new(
                Vendor::Finnhub,
                FailureKind::Upstream,
                None,
                format!(
                    "earnings calendar: {a} alone answered {} rows, the vendor's cap",
                    page.len()
                ),
            ));
        }
        let mid = a + chrono::Duration::days((b - a).num_days() / 2);
        // Earlier half on top, so it is asked first.
        todo.push((mid + chrono::Duration::days(1), b));
        todo.push((a, mid));
    }
    Ok(rows)
}

impl Finnhub {
    /// Finnhub's basic financials for one symbol (`/stock/metric?metric=all`):
    /// the `metric` object as sent, numeric values only (a few keys carry
    /// dates or strings). `None` when Finnhub has no metrics for the symbol.
    /// The caller picks the keys it reads; the raw object is kept so a key
    /// read wrong can be fixed without a re-read.
    pub async fn basic_metrics(
        &self,
        symbol: &str,
    ) -> SourceResult<Option<serde_json::Map<String, serde_json::Value>>> {
        self.pacer.slot().await;
        let raw = self
            .client
            .stock()
            .basic_financials(symbol)
            .await
            .map_err(vendor_err)?;
        Ok(numeric_metrics(raw.metric.as_ref()))
    }
}

/// The numeric entries of a `metric` object; `None` when it is absent, not
/// an object, or holds no numbers.
pub fn numeric_metrics(
    metric: Option<&serde_json::Value>,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    let obj = metric?.as_object()?;
    let out: serde_json::Map<String, serde_json::Value> = obj
        .iter()
        .filter(|(_, v)| v.is_number())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    (!out.is_empty()).then_some(out)
}

impl EarningsSource for Finnhub {
    async fn earnings(&self, from: NaiveDate, to: NaiveDate) -> SourceResult<Vec<EarningsEvent>> {
        let raw = uncapped(from, to, CALENDAR_ROW_CAP, |a, b| async move {
            self.pacer.slot().await;
            self.client
                .calendar()
                .earnings(&a.to_string(), &b.to_string())
                .await
                .map(|r| r.earnings_calendar)
                .map_err(vendor_err)
        })
        .await?;
        Ok(map_earnings(&raw))
    }
}

impl NewsSource for Finnhub {
    async fn news(
        &self,
        symbol: &str,
        since: DateTime<Utc>,
        limit: u32,
    ) -> SourceResult<Vec<NewsItem>> {
        self.pacer.slot().await;
        let to = Utc::now().date_naive();
        let raw = self
            .client
            .news()
            .company_news(symbol, &since.date_naive().to_string(), &to.to_string())
            .await
            .map_err(vendor_err)?;
        let mut items: Vec<NewsItem> = raw
            .iter()
            .filter_map(|a| map_news(a, symbol, self.text))
            .filter(|n| n.published_at >= since)
            .collect();
        // Finnhub's order is not documented; sort newest first ourselves.
        items.sort_by_key(|n| std::cmp::Reverse(n.published_at));
        items.truncate(limit as usize);
        Ok(items)
    }
}

impl ProfileSource for Finnhub {
    async fn profile(&self, symbol: &str) -> SourceResult<CompanyProfile> {
        self.pacer.slot().await;
        let raw = self
            .client
            .stock()
            .company_profile2(symbol)
            .await
            .map_err(vendor_err)?;
        map_profile(symbol, &raw)
    }
}

// ---------- pure mapping ----------

/// Earnings rows, in date then symbol order. A row without a symbol or a
/// parseable date is dropped: it cannot black out anything.
pub fn map_earnings(rows: &[FhEarnings]) -> Vec<EarningsEvent> {
    let mut out: Vec<EarningsEvent> = rows
        .iter()
        .filter_map(|r| {
            let symbol = r.symbol.as_deref().filter(|s| !s.is_empty())?.to_string();
            let date = NaiveDate::parse_from_str(r.date.as_deref()?, "%Y-%m-%d").ok()?;
            Some(EarningsEvent {
                symbol,
                date,
                time: match r.hour.as_deref() {
                    Some("bmo") => ReportTime::BeforeOpen,
                    Some("amc") => ReportTime::AfterClose,
                    Some("dmh") => ReportTime::DuringMarket,
                    _ => ReportTime::Unknown,
                },
                eps_estimate: r.eps_estimate,
                revenue_estimate: r.revenue_estimate,
                fiscal_quarter: r.quarter,
                fiscal_year: r.year,
                eps_actual: r.eps_actual,
                revenue_actual: r.revenue_actual,
            })
        })
        .collect();
    out.sort_by(|a, b| (a.date, &a.symbol).cmp(&(b.date, &b.symbol)));
    out
}

pub fn map_news(a: &NewsArticle, symbol: &str, limits: TextLimits) -> Option<NewsItem> {
    let headline = clean(a.headline.as_deref()?, limits.headline_chars);
    if headline.is_empty() {
        return None;
    }
    let published_at = DateTime::from_timestamp(a.datetime?, 0)?;
    let symbols = match a.related.as_deref().filter(|r| !r.is_empty()) {
        Some(r) => r.split(',').map(|s| s.trim().to_string()).collect(),
        None => vec![symbol.to_string()],
    };
    Some(NewsItem {
        vendor: Vendor::Finnhub,
        publisher: clean_opt(a.source.as_deref(), limits.headline_chars),
        headline,
        summary: clean_opt(a.summary.as_deref(), limits.summary_chars),
        url: a.url.clone().filter(|u| u.starts_with("https://")),
        published_at,
        symbols,
        sentiment: None,
    })
}

/// Finnhub reports market cap and shares outstanding in millions.
const MILLION: Decimal = Decimal::from_parts(1_000_000, 0, 0, false, 0);

/// An empty object is Finnhub's answer for an unknown symbol.
pub fn map_profile(symbol: &str, p: &FhProfile) -> SourceResult<CompanyProfile> {
    if p.ticker.is_none() && p.name.is_none() {
        return Err(SourceError::new(
            Vendor::Finnhub,
            FailureKind::NotFound,
            None,
            format!("no profile for {symbol}"),
        ));
    }
    Ok(CompanyProfile {
        symbol: p.ticker.clone().unwrap_or_else(|| symbol.to_string()),
        name: p.name.clone(),
        industry: p.finnhub_industry.clone().filter(|s| !s.is_empty()),
        exchange: p.exchange.clone(),
        country: p.country.clone(),
        market_cap_usd: p.market_capitalization.map(|m| m * MILLION),
        shares_outstanding: p.share_outstanding.map(|s| s * MILLION),
        ipo: p
            .ipo
            .as_deref()
            .and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn d(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }

    /// A calendar that answers as Finnhub does: the window's rows, latest
    /// date first, cut at `cap`. `per_day[i]` is how many rows the i-th day
    /// from `start` holds.
    struct FakeCalendar {
        start: NaiveDate,
        per_day: Vec<usize>,
        cap: usize,
        asked: RefCell<Vec<(NaiveDate, NaiveDate)>>,
    }

    impl FakeCalendar {
        fn all(&self) -> Vec<(NaiveDate, usize)> {
            self.per_day
                .iter()
                .enumerate()
                .flat_map(|(i, &n)| {
                    let day = self.start + chrono::Duration::days(i as i64);
                    (0..n).map(move |k| (day, k))
                })
                .collect()
        }
        async fn page(&self, a: NaiveDate, b: NaiveDate) -> SourceResult<Vec<(NaiveDate, usize)>> {
            self.asked.borrow_mut().push((a, b));
            let mut rows: Vec<_> = self
                .all()
                .into_iter()
                .filter(|(day, _)| (a..=b).contains(day))
                .collect();
            rows.sort_by(|x, y| y.cmp(x));
            rows.truncate(self.cap);
            Ok(rows)
        }
    }

    fn vendor(per_day: Vec<usize>, cap: usize) -> FakeCalendar {
        FakeCalendar {
            start: d("2026-10-26"),
            per_day,
            cap,
            asked: RefCell::new(Vec::new()),
        }
    }

    fn sorted(mut rows: Vec<(NaiveDate, usize)>) -> Vec<(NaiveDate, usize)> {
        rows.sort();
        rows
    }

    #[tokio::test]
    async fn a_window_under_the_cap_is_one_request() {
        let v = vendor(vec![2, 3, 1], 10);
        let rows = uncapped(d("2026-10-26"), d("2026-10-28"), 10, |a, b| v.page(a, b))
            .await
            .unwrap();
        assert_eq!(sorted(rows), sorted(v.all()));
        assert_eq!(v.asked.borrow().len(), 1);
    }

    /// What S1 saw: one request for a busy window keeps the latest dates
    /// and loses the earliest, so a stock reporting tomorrow is missing.
    /// Split until every window is under the cap, every row comes back,
    /// once.
    #[tokio::test]
    async fn a_full_page_is_split_until_every_row_is_back_once() {
        // 14 days, 4 rows a day = 56 rows against a cap of 10.
        let v = vendor(vec![4; 14], 10);
        let (from, to) = (d("2026-10-26"), d("2026-11-08"));
        let one = v.page(from, to).await.unwrap();
        assert_eq!(one.len(), 10);
        assert!(
            one.iter().all(|(day, _)| *day >= d("2026-11-06")),
            "the vendor keeps the latest dates"
        );
        v.asked.borrow_mut().clear();

        let rows = uncapped(from, to, 10, |a, b| v.page(a, b)).await.unwrap();
        assert_eq!(rows.len(), 56);
        assert_eq!(sorted(rows), sorted(v.all()));
        // Every window asked lies inside the request, and no two windows
        // that answered under the cap overlap.
        let asked = v.asked.borrow();
        assert!(asked.iter().all(|(a, b)| from <= *a && a <= b && *b <= to));
        assert!(asked.len() <= 2 * 14, "{} requests", asked.len());
    }

    /// A page of exactly the cap might be complete, but the vendor cannot
    /// say, so it is split too; the rows come back once either way.
    #[tokio::test]
    async fn exactly_the_cap_is_treated_as_a_full_page() {
        let v = vendor(vec![5, 5], 10);
        let rows = uncapped(d("2026-10-26"), d("2026-10-27"), 10, |a, b| v.page(a, b))
            .await
            .unwrap();
        assert_eq!(sorted(rows), sorted(v.all()));
        assert_eq!(v.asked.borrow().len(), 3);
    }

    #[tokio::test]
    async fn one_day_at_the_cap_is_an_error_not_a_short_calendar() {
        let v = vendor(vec![1, 12, 1], 10);
        let e = uncapped(d("2026-10-26"), d("2026-10-28"), 10, |a, b| v.page(a, b))
            .await
            .unwrap_err();
        assert_eq!((e.vendor, e.kind), (Vendor::Finnhub, FailureKind::Upstream));
        assert!(e.message.contains("2026-10-27"), "{}", e.message);
    }

    #[tokio::test]
    async fn a_failed_request_fails_the_whole_calendar() {
        let calls = RefCell::new(0);
        let e = uncapped::<(), _, _>(d("2026-10-26"), d("2026-11-08"), 10, |_, _| {
            *calls.borrow_mut() += 1;
            let n = *calls.borrow();
            async move {
                if n == 1 {
                    Ok(vec![(); 10])
                } else {
                    Err(SourceError::from_status(Vendor::Finnhub, 429, "slow down"))
                }
            }
        })
        .await
        .unwrap_err();
        assert_eq!(e.kind, FailureKind::RateLimited);
    }
}
