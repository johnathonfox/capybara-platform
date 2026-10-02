//! FRED: macro series observations (fed funds, Treasury yields, VIX, CPI,
//! unemployment). Values arrive as strings, so they parse straight to
//! `Decimal`; FRED writes `"."` for a date with no value.

use std::str::FromStr;
use std::time::Duration;

use fred_client_rs::params::query::{ObservationParams, QueryParams};
use fred_client_rs::types::common::SortOrder;
use fred_client_rs::types::observation::Observations;
use fred_client_rs::{FredClient, FredError};
use rust_decimal::Decimal;

use crate::pace::Pacer;
use crate::types::MacroObservation;
use crate::{FailureKind, MacroSource, SourceError, SourceResult, Vendor};

#[derive(Debug, Clone)]
pub struct FredConfig {
    pub api_key: String,
    /// `None` for the vendor default host.
    pub base_url: Option<String>,
    pub min_interval: Duration,
    pub timeout: Duration,
}

pub struct Fred {
    client: FredClient,
    pacer: Pacer,
}

impl Fred {
    pub fn new(cfg: &FredConfig) -> SourceResult<Self> {
        let mut b = FredClient::builder()
            .api_key(cfg.api_key.clone())
            .timeout(cfg.timeout);
        if let Some(base) = &cfg.base_url {
            b = b.base_url(base.trim_end_matches('/'));
        }
        let client = b.build().map_err(vendor_err)?;
        Ok(Self {
            client,
            pacer: Pacer::new(cfg.min_interval),
        })
    }
}

/// FRED v1 authenticates with `api_key` in the query string, and a reqwest
/// error's `Display` includes the URL. Drop the URL and scrub the message, so
/// the key cannot reach a log line or a stored `source_status`.
fn vendor_err(e: FredError) -> SourceError {
    let v = Vendor::Fred;
    match e {
        FredError::Request(e) => SourceError::new(
            v,
            FailureKind::Upstream,
            None,
            redact(&e.without_url().to_string()),
        ),
        FredError::Api { code, message } => SourceError::from_status(v, code, redact(&message)),
        FredError::Parse(m) => SourceError::malformed(v, redact(&m)),
        other => SourceError::new(v, FailureKind::Malformed, None, redact(&other.to_string())),
    }
}

/// Replace the value of any `api_key=` parameter with `<redacted>`.
pub(crate) fn redact(msg: &str) -> String {
    const NEEDLE: &str = "api_key=";
    let mut out = String::with_capacity(msg.len());
    let mut rest = msg;
    while let Some(i) = rest.find(NEEDLE) {
        out.push_str(&rest[..i + NEEDLE.len()]);
        out.push_str("<redacted>");
        let tail = &rest[i + NEEDLE.len()..];
        let end = tail
            .find(|c: char| c == '&' || c == ')' || c == '"' || c.is_whitespace())
            .unwrap_or(tail.len());
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

impl MacroSource for Fred {
    async fn observations(&self, series: &str, limit: u32) -> SourceResult<Vec<MacroObservation>> {
        self.pacer.slot().await;
        let params = ObservationParams::new()
            .base(QueryParams::new().sort_order(SortOrder::Desc).limit(limit));
        let raw = self
            .client
            .series_observations(series, params)
            .await
            .map_err(vendor_err)?;
        map_observations(series, &raw)
    }
}

/// Observations, newest first as requested. `"."` and an absent value read
/// `None`; any other non-numeric value is malformed.
pub fn map_observations(series: &str, raw: &Observations) -> SourceResult<Vec<MacroObservation>> {
    raw.items
        .iter()
        .map(|o| {
            let value = match o.value.as_deref().map(str::trim) {
                None | Some(".") | Some("") => None,
                Some(v) => Some(
                    Decimal::from_str_exact(v)
                        .or_else(|_| Decimal::from_str(v))
                        .map_err(|_| {
                            SourceError::malformed(
                                Vendor::Fred,
                                format!("{series} {}: value {v:?}", o.date),
                            )
                        })?,
                ),
            };
            Ok(MacroObservation {
                series: series.to_string(),
                date: o.date,
                value,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_every_api_key_param() {
        let msg = "error sending request for url (https://api.stlouisfed.org/fred/series/observations?series_id=DFF&api_key=abc123&file_type=json)";
        let r = redact(msg);
        assert!(!r.contains("abc123"), "{r}");
        assert!(r.contains("api_key=<redacted>&file_type=json)"), "{r}");
        assert_eq!(
            redact("a api_key=x b api_key=y"),
            "a api_key=<redacted> b api_key=<redacted>"
        );
        assert_eq!(redact("no key here"), "no key here");
        assert_eq!(
            redact("trailing api_key=zzz"),
            "trailing api_key=<redacted>"
        );
    }
}
