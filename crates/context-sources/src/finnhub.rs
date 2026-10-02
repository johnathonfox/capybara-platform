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
        }
    }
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

impl EarningsSource for Finnhub {
    async fn earnings(&self, from: NaiveDate, to: NaiveDate) -> SourceResult<Vec<EarningsEvent>> {
        self.pacer.slot().await;
        let raw = self
            .client
            .calendar()
            .earnings(&from.to_string(), &to.to_string())
            .await
            .map_err(vendor_err)?;
        Ok(map_earnings(&raw.earnings_calendar))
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
