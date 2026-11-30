//! Polled news, mapped for core-api: only an article's watched symbols are
//! kept (an article with none is dropped), and its dedupe key is a hash of
//! its url and headline, so the overlap between polls is free.
//!
//! Headline and summary arrive cleaned and capped by `context-sources`; they
//! stay untrusted text all the way to the phone (CLAUDE.md legacy lessons).

use std::collections::HashSet;

use chrono::{DateTime, Duration, Utc};
use context_sources::NewsItem;
use contracts::watch::NewWatchNews;
use sha2::{Digest, Sha256};

pub fn dedupe_key(url: Option<&str>, headline: &str) -> String {
    let mut h = Sha256::new();
    h.update(url.unwrap_or("").as_bytes());
    h.update(b"\n");
    h.update(headline.as_bytes());
    let hex: String = h
        .finalize()
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("alpaca:{hex}")
}

pub fn map(items: &[NewsItem], watched: &HashSet<String>) -> Vec<NewWatchNews> {
    let mut seen = HashSet::new();
    items
        .iter()
        .filter_map(|n| {
            let symbols: Vec<String> = n
                .symbols
                .iter()
                .map(|s| s.to_ascii_uppercase())
                .filter(|s| watched.contains(s))
                .collect::<Vec<_>>();
            if symbols.is_empty() || n.headline.trim().is_empty() {
                return None;
            }
            let key = dedupe_key(n.url.as_deref(), &n.headline);
            if !seen.insert(key.clone()) {
                return None;
            }
            let mut symbols = symbols;
            symbols.dedup();
            Some(NewWatchNews {
                dedupe_key: key,
                published_at_ns: n.published_at.timestamp_nanos_opt()?,
                publisher: n.publisher.clone(),
                headline: n.headline.clone(),
                summary: n.summary.clone(),
                url: n.url.clone(),
                symbols,
            })
        })
        .collect()
}

/// The window the next poll reads: from the last poll's end less the
/// overlap, or the backfill on the first poll, to now.
pub fn window(
    last_until: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    backfill_mins: i64,
    overlap_mins: i64,
) -> (DateTime<Utc>, DateTime<Utc>) {
    let since = match last_until {
        Some(t) => t - Duration::minutes(overlap_mins),
        None => now - Duration::minutes(backfill_mins),
    };
    (since.min(now), now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use context_sources::Vendor;

    fn item(url: &str, headline: &str, syms: &[&str]) -> NewsItem {
        NewsItem {
            vendor: Vendor::Alpaca,
            publisher: Some("Benzinga".into()),
            headline: headline.into(),
            summary: None,
            url: Some(url.into()),
            published_at: Utc.with_ymd_and_hms(2026, 11, 30, 12, 0, 0).unwrap(),
            symbols: syms.iter().map(|s| s.to_string()).collect(),
            sentiment: None,
        }
    }

    #[test]
    fn only_watched_symbols_are_kept_and_duplicates_drop() {
        let watched: HashSet<String> = ["NVDA", "AMD"].iter().map(|s| s.to_string()).collect();
        let out = map(
            &[
                item("u1", "Chips fall", &["NVDA", "AAPL", "amd"]),
                item("u2", "Apple news", &["AAPL"]),
                item("u1", "Chips fall", &["NVDA"]),
                item("u3", " ", &["NVDA"]),
            ],
            &watched,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].symbols, vec!["NVDA", "AMD"]);
        assert_eq!(out[0].dedupe_key, dedupe_key(Some("u1"), "Chips fall"));
        assert!(out[0].dedupe_key.starts_with("alpaca:"));
        assert_eq!(out[0].dedupe_key.len(), "alpaca:".len() + 32);
    }

    #[test]
    fn the_window_overlaps_the_last_poll_or_backfills_the_first() {
        let now = Utc.with_ymd_and_hms(2026, 11, 30, 12, 0, 0).unwrap();
        assert_eq!(window(None, now, 120, 15).0, now - Duration::minutes(120));
        let last = now - Duration::minutes(2);
        assert_eq!(
            window(Some(last), now, 120, 15).0,
            last - Duration::minutes(15)
        );
        assert_eq!(window(Some(last), now, 120, 15).1, now);
    }
}
