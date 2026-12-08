//! SEC EDGAR (F-50 option B, DECISIONS 46): the free, keyless source of a
//! listed company's share count and industry, replacing Massive's ticker
//! details in universe-facts.
//!
//! - `www.sec.gov/files/company_tickers_exchange.json`: ticker -> CIK and
//!   exchange, one row per listed line (`BRK-A` and `BRK-B` share a CIK).
//! - `data.sec.gov/api/xbrl/frames/{taxonomy}/{tag}/shares/{period}.json`:
//!   one value per company for one XBRL concept and calendar period. The
//!   cover page's `dei:EntityCommonStockSharesOutstanding` (instant periods,
//!   `CY2026Q3I`) is the share count; a company that reports it per class
//!   carries a dimension and is left out of the frame, so
//!   `us-gaap:WeightedAverageNumberOfSharesOutstandingBasic` (duration
//!   periods, `CY2026Q3`) is the fallback, a count across classes.
//! - `data.sec.gov/submissions/CIK##########.json`: the company's SIC code.
//!
//! SEC's fair-access policy asks for a declared User-Agent with a contact and
//! at most ten requests a second. The contact is the operator's
//! (`SEC_USER_AGENT`, never in code); www.sec.gov answers 403 without one.
//!
//! Share counts are integers on the wire; a fractional count (19 of 4,218 in
//! the 2026-Q3 cover-page frame, all tiny filers) is not a share count and is
//! dropped. Numbers are read from the raw JSON token, never through `f64`.

use std::collections::HashMap;
use std::str::FromStr;
use std::time::Duration;

use chrono::NaiveDate;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::value::RawValue;

use crate::pace::Pacer;
use crate::symdir::upstream;
use crate::{SourceError, SourceResult, Vendor};

/// A listed line and its filer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompanyTicker {
    /// SEC's spelling (`BRK-B`).
    pub ticker: String,
    pub cik: u64,
    /// SEC's exchange name (`Nasdaq`, `NYSE`, `OTC`, `CBOE`), `None` when
    /// it states none.
    pub exchange: Option<String>,
}

/// One company's value in a frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameValue {
    pub cik: u64,
    /// The date the value is as of (an instant), or the period's end.
    pub end: NaiveDate,
    pub shares: u64,
}

/// `company_tickers_exchange.json`: `{"fields":["cik","name","ticker",
/// "exchange"],"data":[[320193,"Apple Inc.","AAPL","Nasdaq"],...]}`. The
/// columns are found by name.
pub fn map_company_tickers(body: &[u8]) -> SourceResult<Vec<CompanyTicker>> {
    #[derive(Deserialize)]
    struct Raw {
        fields: Vec<String>,
        data: Vec<Vec<serde_json::Value>>,
    }
    let raw: Raw = serde_json::from_slice(body)
        .map_err(|e| SourceError::malformed(Vendor::Sec, format!("company tickers: {e}")))?;
    let col = |name: &str| {
        raw.fields.iter().position(|f| f == name).ok_or_else(|| {
            SourceError::malformed(Vendor::Sec, format!("company tickers lack '{name}'"))
        })
    };
    let (c_cik, c_ticker, c_exchange) = (col("cik")?, col("ticker")?, col("exchange")?);
    let out: Vec<CompanyTicker> = raw
        .data
        .iter()
        .filter_map(|row| {
            Some(CompanyTicker {
                cik: row.get(c_cik)?.as_u64()?,
                ticker: row.get(c_ticker)?.as_str()?.trim().to_string(),
                exchange: row
                    .get(c_exchange)
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
                    .filter(|s| !s.is_empty()),
            })
        })
        .filter(|t| !t.ticker.is_empty())
        .collect();
    if out.is_empty() {
        return Err(SourceError::malformed(
            Vendor::Sec,
            "company tickers: no rows",
        ));
    }
    Ok(out)
}

/// A frame's values. A row whose value is not a positive whole number, or
/// whose dates do not parse, is dropped.
pub fn map_frame(body: &[u8]) -> SourceResult<Vec<FrameValue>> {
    #[derive(Deserialize)]
    struct Row<'a> {
        cik: u64,
        end: String,
        #[serde(borrow)]
        val: &'a RawValue,
    }
    #[derive(Deserialize)]
    struct Raw<'a> {
        uom: String,
        #[serde(borrow)]
        data: Vec<Row<'a>>,
    }
    let raw: Raw = serde_json::from_slice(body)
        .map_err(|e| SourceError::malformed(Vendor::Sec, format!("frame: {e}")))?;
    if raw.uom != "shares" {
        return Err(SourceError::malformed(
            Vendor::Sec,
            format!("frame unit is '{}', not shares", raw.uom),
        ));
    }
    Ok(raw
        .data
        .iter()
        .filter_map(|r| {
            let v = Decimal::from_str(r.val.get()).ok()?;
            if v <= Decimal::ZERO || !v.fract().is_zero() {
                return None;
            }
            Some(FrameValue {
                cik: r.cik,
                end: NaiveDate::parse_from_str(&r.end, "%Y-%m-%d").ok()?,
                shares: v.to_u64()?,
            })
        })
        .collect())
}

/// The SIC code in a submissions record, `None` when blank (most funds).
pub fn map_submissions_sic(body: &[u8]) -> SourceResult<Option<String>> {
    #[derive(Deserialize)]
    struct Raw {
        sic: Option<String>,
    }
    let raw: Raw = serde_json::from_slice(body)
        .map_err(|e| SourceError::malformed(Vendor::Sec, format!("submissions: {e}")))?;
    Ok(raw
        .sic
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit())))
}

/// Per company, the value with the newest `end` across frames. Frames are
/// passed newest period first, so a tie keeps the newer period's value.
pub fn newest_per_cik(frames: &[Vec<FrameValue>]) -> HashMap<u64, FrameValue> {
    let mut out: HashMap<u64, FrameValue> = HashMap::new();
    for frame in frames {
        for v in frame {
            match out.get(&v.cik) {
                Some(have) if have.end >= v.end => {}
                _ => {
                    out.insert(v.cik, v.clone());
                }
            }
        }
    }
    out
}

/// Everything the adapter needs; universe-facts fills it from env.
#[derive(Debug, Clone)]
pub struct EdgarConfig {
    /// The operator's declared client and contact.
    pub user_agent: String,
    /// `https://www.sec.gov`
    pub www_base_url: String,
    /// `https://data.sec.gov`
    pub data_base_url: String,
    /// At least 100 ms: SEC's ceiling is ten requests a second.
    pub min_interval: Duration,
    pub timeout: Duration,
}

pub struct Edgar {
    http: reqwest::Client,
    www: String,
    data: String,
    pacer: Pacer,
}

impl Edgar {
    pub fn new(cfg: &EdgarConfig) -> SourceResult<Self> {
        if cfg.user_agent.trim().is_empty() {
            return Err(SourceError::malformed(
                Vendor::Sec,
                "SEC requires a declared User-Agent with a contact",
            ));
        }
        let http = reqwest::Client::builder()
            .user_agent(cfg.user_agent.trim())
            .timeout(cfg.timeout)
            .gzip(true)
            .build()
            .map_err(|e| SourceError::malformed(Vendor::Sec, e.to_string()))?;
        Ok(Self {
            http,
            www: cfg.www_base_url.trim_end_matches('/').to_string(),
            data: cfg.data_base_url.trim_end_matches('/').to_string(),
            pacer: Pacer::new(cfg.min_interval.max(Duration::from_millis(100))),
        })
    }

    pub async fn company_tickers(&self) -> SourceResult<Vec<CompanyTicker>> {
        let body = self
            .get(&format!("{}/files/company_tickers_exchange.json", self.www))
            .await?;
        map_company_tickers(&body)
    }

    /// One frame (`"dei"`, `"EntityCommonStockSharesOutstanding"`,
    /// `"CY2026Q3I"`). `Ok(None)` when SEC has no such frame yet (404).
    pub async fn frame(
        &self,
        taxonomy: &str,
        tag: &str,
        period: &str,
    ) -> SourceResult<Option<Vec<FrameValue>>> {
        let url = format!(
            "{}/api/xbrl/frames/{taxonomy}/{tag}/shares/{period}.json",
            self.data
        );
        match self.get(&url).await {
            Ok(body) => map_frame(&body).map(Some),
            Err(e) if e.status == Some(404) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The company's SIC code. `Ok(None)` when blank or unknown (404).
    pub async fn sic(&self, cik: u64) -> SourceResult<Option<String>> {
        let url = format!("{}/submissions/CIK{cik:010}.json", self.data);
        match self.get(&url).await {
            Ok(body) => map_submissions_sic(&body),
            Err(e) if e.status == Some(404) => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn get(&self, url: &str) -> SourceResult<Vec<u8>> {
        self.pacer.slot().await;
        let resp = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|e| upstream(Vendor::Sec, e))?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(|e| upstream(Vendor::Sec, e))?;
        if status != 200 {
            return Err(SourceError::from_status(
                Vendor::Sec,
                status,
                String::from_utf8_lossy(&body),
            ));
        }
        Ok(body.to_vec())
    }
}

/// The calendar quarter (year, 1..=4) a date falls in, and the `n`
/// quarters before it, newest first: SEC's frame periods (`CY2026Q3`).
pub fn quarters_back(day: NaiveDate, n: usize) -> Vec<String> {
    use chrono::Datelike;
    let (mut y, mut q) = (day.year(), (day.month() - 1) / 3 + 1);
    let mut out = Vec::with_capacity(n + 1);
    for _ in 0..=n {
        out.push(format!("CY{y}Q{q}"));
        if q == 1 {
            y -= 1;
            q = 4;
        } else {
            q -= 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quarters_walk_back_across_the_year() {
        let d = NaiveDate::from_ymd_opt(2026, 2, 3).unwrap();
        assert_eq!(quarters_back(d, 2), ["CY2026Q1", "CY2025Q4", "CY2025Q3"]);
        let d = NaiveDate::from_ymd_opt(2026, 12, 8).unwrap();
        assert_eq!(quarters_back(d, 0), ["CY2026Q4"]);
    }

    #[test]
    fn the_newest_end_wins() {
        let v = |cik, m, shares| FrameValue {
            cik,
            end: NaiveDate::from_ymd_opt(2026, m, 1).unwrap(),
            shares,
        };
        let got = newest_per_cik(&[
            vec![v(1, 10, 100), v(2, 7, 5)],
            vec![v(1, 11, 200), v(3, 4, 9)],
        ]);
        assert_eq!(got[&1].shares, 200);
        assert_eq!(got[&2].shares, 5);
        assert_eq!(got[&3].shares, 9);
    }
}
