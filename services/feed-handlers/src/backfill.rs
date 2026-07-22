//! REST gap backfill: when a session ends (before reconnecting), fetch the
//! trades that may have been missed during the disconnect window via Alpaca's
//! REST trades endpoint, normalize them through the SAME decoder the stream
//! uses (`marketdata::alpaca::parse_rest_trades`), and produce them onto
//! `md.trades.v1`.
//!
//! Alpaca trade ids aren't a dense per-symbol sequence, so gaps are detected
//! by DISCONNECT WINDOW, not per-trade seq: the caller tracks the max
//! `ts_event_ns` seen per instrument while streaming ([`update_last_ts`]) and
//! backfills `(last_ts, now]` per symbol after a session ends. Overlap with
//! the re-subscribed stream is absorbed downstream by the Timescale writer's
//! `ON CONFLICT` on `(ts_event, instrument_id, source, seq)` — `seq` here is
//! the real Alpaca trade id, so a trade seen twice collapses to one row.
//!
//! Pacing: outbound REST calls go through a [`RateGate`] (LESSONS §4 — pace
//! client-side; an SDK 429-retry hang is worse than waiting for a slot).

use std::collections::HashMap;
use std::time::Duration;

use anyhow::Context;
use bus::Producer;
use contracts::registry::Registry;
use serde::Deserialize;
use tracing::warn;

use common::rate::RateGate;
use common::time::now_unix_ns;
use contracts::proto::market::Source;
use marketdata::alpaca::parse_rest_trades;

const M_BACKFILL_TRADES: &str = "feed_backfill_trades_total";
const M_BACKFILL_REQUESTS: &str = "feed_backfill_requests_total";
const M_BACKFILL_ERRORS: &str = "feed_backfill_errors_total";

/// Page size requested per REST call. Not an env knob (CLAUDE.md: no config
/// constants for business values) — this is a technical page-size bound well
/// under Alpaca's documented max, chosen so a single page comfortably covers
/// a typical disconnect window without over-fetching.
const PAGE_LIMIT: u32 = 1000;

/// Defensive bound on pages fetched per symbol per backfill window. Not a
/// business/env knob — a technical circuit breaker: a misbehaving endpoint
/// that always returns a `next_page_token` would otherwise loop forever
/// (rate-gated, but never returning), blocking the caller from reconnecting
/// the stream. 50 pages * `PAGE_LIMIT` (1000) = 50k trades per symbol per
/// window, far beyond what a real disconnect window should ever produce.
const MAX_PAGES: u32 = 50;

pub fn describe_backfill_metrics() {
    metrics::describe_counter!(
        M_BACKFILL_TRADES,
        "trades produced to md.trades.v1 via REST gap backfill"
    );
    metrics::describe_counter!(M_BACKFILL_REQUESTS, "REST backfill page requests issued");
    metrics::describe_counter!(
        M_BACKFILL_ERRORS,
        "REST backfill requests/pages that failed or contained malformed elements"
    );
}

/// Build the `GET /v2/stocks/{symbol}/trades` URL for one page of the window
/// `(start_ns, end_ns]`. Pure — no I/O — so it's exactly unit-testable. The
/// symbol and page token are percent-encoded; equity tickers never need it in
/// practice, but a REST-returned token might contain characters (`+`, `=`)
/// that do.
pub fn trades_url(
    base: &str,
    alpaca_symbol: &str,
    start_ns: i64,
    end_ns: i64,
    limit: u32,
    page_token: Option<&str>,
) -> String {
    let mut url = format!(
        "{base}/v2/stocks/{symbol}/trades?start={start}&end={end}&limit={limit}",
        base = base.trim_end_matches('/'),
        symbol = encode_component(alpaca_symbol),
        start = ns_to_rfc3339(start_ns),
        end = ns_to_rfc3339(end_ns),
    );
    if let Some(token) = page_token {
        url.push_str("&page_token=");
        url.push_str(&encode_component(token));
    }
    url
}

/// Keep the max `ts_event_ns` seen per instrument. Called for every trade the
/// stream decodes (whether or not it produces successfully) so the tracked
/// watermark reflects what the feed handler has SEEN, driving the backfill
/// window on the next reconnect. Newer timestamps replace the stored value;
/// older/equal ones are ignored (out-of-order trades within a batch must
/// never move the watermark backwards).
pub fn update_last_ts(map: &mut HashMap<String, i64>, instrument_id: &str, ts_event_ns: i64) {
    map.entry(instrument_id.to_string())
        .and_modify(|existing| {
            if ts_event_ns > *existing {
                *existing = ts_event_ns;
            }
        })
        .or_insert(ts_event_ns);
}

/// Percent-encode a URL path/query component, leaving RFC 3986 "unreserved"
/// characters (`ALPHA / DIGIT / "-" / "." / "_" / "~"`) untouched.
fn encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Format Unix nanoseconds as the RFC3339 (nanosecond precision) string
/// Alpaca's REST `start`/`end` query params expect.
fn ns_to_rfc3339(ns: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_nanos(ns)
        .format("%Y-%m-%dT%H:%M:%S%.9fZ")
        .to_string()
}

/// The `next_page_token` field of a REST trades response body, parsed
/// separately from `parse_rest_trades` (which normalizes trades but doesn't
/// surface pagination). A body that isn't parseable in this shape yields
/// `None` — `parse_rest_trades` on the same body is the source of truth for
/// whether the page itself was valid; this is a secondary, best-effort read.
#[derive(Deserialize)]
struct PageToken {
    next_page_token: Option<String>,
}

fn next_page_token(body: &str) -> Option<String> {
    serde_json::from_str::<PageToken>(body)
        .ok()
        .and_then(|p| p.next_page_token)
}

/// REST gap backfiller: paces outbound calls through a [`RateGate`] shared
/// across every symbol and every reconnect (the gate's state persists in
/// `run`'s loop, so back-to-back backfills after successive reconnects still
/// respect the minimum interval).
pub struct RestBackfiller {
    client: reqwest::Client,
    base_url: String,
    api_key: String,
    api_secret: String,
    gate: RateGate,
    limit: u32,
}

impl RestBackfiller {
    pub fn new(
        base_url: String,
        api_key: String,
        api_secret: String,
        min_interval: Duration,
    ) -> Self {
        Self {
            client: reqwest::Client::new(),
            base_url,
            api_key,
            api_secret,
            gate: RateGate::new(min_interval),
            limit: PAGE_LIMIT,
        }
    }

    /// Backfill trades for `alpaca_symbol` over `(start_ns, end_ns]`, paging
    /// until Alpaca stops returning a `next_page_token`. Each page is
    /// normalized through the same `parse_rest_trades` the offline tests
    /// cover, then produced onto `md.trades.v1`. Returns the count of trades
    /// successfully produced. A malformed element within an otherwise-valid
    /// page is warned+counted, not fatal; a request/parse failure aborts the
    /// remaining pages for this symbol and returns `Err` (the caller logs and
    /// moves on to the next symbol — one symbol's backfill failure must not
    /// block the others).
    pub async fn backfill_symbol(
        &mut self,
        alpaca_symbol: &str,
        start_ns: i64,
        end_ns: i64,
        registry: &Registry,
        producer: &Producer,
    ) -> anyhow::Result<u64> {
        let mut produced: u64 = 0;
        let mut page_token: Option<String> = None;
        for _ in 0..MAX_PAGES {
            self.gate.wait().await;
            let url = trades_url(
                &self.base_url,
                alpaca_symbol,
                start_ns,
                end_ns,
                self.limit,
                page_token.as_deref(),
            );
            metrics::counter!(M_BACKFILL_REQUESTS).increment(1);

            let response = self
                .client
                .get(&url)
                .header("APCA-API-KEY-ID", &self.api_key)
                .header("APCA-API-SECRET-KEY", &self.api_secret)
                .send()
                .await
                .inspect_err(|_| {
                    metrics::counter!(M_BACKFILL_ERRORS).increment(1);
                })
                .context("backfill REST request failed")?;

            if !response.status().is_success() {
                metrics::counter!(M_BACKFILL_ERRORS).increment(1);
                anyhow::bail!(
                    "backfill REST request for {alpaca_symbol} failed: {}",
                    response.status()
                );
            }

            let body = response
                .text()
                .await
                .inspect_err(|_| {
                    metrics::counter!(M_BACKFILL_ERRORS).increment(1);
                })
                .context("read backfill response body")?;

            // equity backfill → SIP tape
            let page = parse_rest_trades(&body, registry, now_unix_ns(), Source::AlpacaSip as i32)
                .inspect_err(|_| {
                    metrics::counter!(M_BACKFILL_ERRORS).increment(1);
                })
                .context("parse backfill response body")?;

            if page.malformed > 0 {
                warn!(
                    count = page.malformed,
                    symbol = %alpaca_symbol,
                    "malformed REST trade elements dropped during backfill"
                );
                metrics::counter!(M_BACKFILL_ERRORS).increment(page.malformed);
            }

            for trade in &page.trades {
                match producer.send(trade).await {
                    Ok(()) => {
                        produced += 1;
                        metrics::counter!(M_BACKFILL_TRADES).increment(1);
                    }
                    Err(err) => {
                        warn!(error = %err, symbol = %alpaca_symbol, "backfill produce trade failed");
                        metrics::counter!(M_BACKFILL_ERRORS).increment(1);
                    }
                }
            }

            page_token = next_page_token(&body);
            if page_token.is_none() {
                break;
            }
        }
        // The `for` loop above only exits without `break` when it has run
        // MAX_PAGES times and the last page still carried a `next_page_token`
        // — i.e. the endpoint never signalled "no more pages". Truncate the
        // window rather than loop forever (rate-gated, but never returning,
        // which would block the caller from reconnecting the stream).
        if page_token.is_some() {
            warn!(symbol = %alpaca_symbol, max_pages = MAX_PAGES, "backfill hit MAX_PAGES; window truncated");
            metrics::counter!(M_BACKFILL_ERRORS).increment(1);
        }
        Ok(produced)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trades_url_builds_expected_query_string() {
        // 2024-01-02T09:30:00Z .. 2024-01-02T10:30:00Z
        let start_ns = 1_704_187_800_000_000_000;
        let end_ns = 1_704_191_400_000_000_000;
        let url = trades_url(
            "https://data.alpaca.markets",
            "AAPL",
            start_ns,
            end_ns,
            1000,
            None,
        );
        assert_eq!(
            url,
            "https://data.alpaca.markets/v2/stocks/AAPL/trades?start=2024-01-02T09:30:00.000000000Z&end=2024-01-02T10:30:00.000000000Z&limit=1000"
        );
    }

    #[test]
    fn trades_url_includes_page_token_when_present() {
        let url = trades_url(
            "https://data.alpaca.markets",
            "AAPL",
            0,
            0,
            1000,
            Some("MjAyNC=="),
        );
        assert!(url.ends_with("&page_token=MjAyNC%3D%3D"), "url was {url}");
    }

    #[test]
    fn trades_url_trims_trailing_slash_on_base() {
        let url = trades_url("https://data.alpaca.markets/", "SPY", 0, 0, 500, None);
        assert!(url.starts_with("https://data.alpaca.markets/v2/stocks/SPY/trades?"));
    }

    #[test]
    fn update_last_ts_newer_replaces_older() {
        let mut map = HashMap::new();
        update_last_ts(&mut map, "AAPL.US", 100);
        update_last_ts(&mut map, "AAPL.US", 200);
        assert_eq!(map.get("AAPL.US"), Some(&200));
    }

    #[test]
    fn update_last_ts_older_is_ignored() {
        let mut map = HashMap::new();
        update_last_ts(&mut map, "AAPL.US", 200);
        update_last_ts(&mut map, "AAPL.US", 100);
        assert_eq!(map.get("AAPL.US"), Some(&200));
    }

    #[test]
    fn update_last_ts_first_insert_sets_value() {
        let mut map = HashMap::new();
        update_last_ts(&mut map, "SPY.US", 42);
        assert_eq!(map.get("SPY.US"), Some(&42));
    }

    #[test]
    fn update_last_ts_tracks_multiple_instruments_independently() {
        let mut map = HashMap::new();
        update_last_ts(&mut map, "AAPL.US", 100);
        update_last_ts(&mut map, "SPY.US", 50);
        assert_eq!(map.get("AAPL.US"), Some(&100));
        assert_eq!(map.get("SPY.US"), Some(&50));
    }

    #[test]
    fn next_page_token_reads_present_token() {
        let body = r#"{"trades":[],"symbol":"AAPL","next_page_token":"abc123"}"#;
        assert_eq!(next_page_token(body), Some("abc123".to_string()));
    }

    #[test]
    fn next_page_token_none_when_absent() {
        let body = r#"{"trades":[],"symbol":"AAPL","next_page_token":null}"#;
        assert_eq!(next_page_token(body), None);
    }

    #[test]
    fn next_page_token_none_on_unparseable_body() {
        assert_eq!(next_page_token("not json"), None);
    }
}
