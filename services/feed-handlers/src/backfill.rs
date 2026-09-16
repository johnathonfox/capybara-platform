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
use tracing::warn;

use crate::config::EquityFeed;
use common::rate::RateGate;
use common::time::now_unix_ns;
use marketdata::alpaca::normalize_rest_trade;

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

/// Format Unix nanoseconds as the RFC3339 (nanosecond precision) string
/// Alpaca's REST `start`/`end` query params expect.
/// Nanoseconds since epoch as a `DateTime<Utc>`, which is what the SDK's
/// request type takes. Replaces the hand-rolled RFC3339 formatting: the SDK
/// serializes the timestamp itself, so there is one fewer string format to get
/// wrong.
fn ns_to_utc(ns: i64) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::from_timestamp_nanos(ns)
}

/// REST gap backfiller: paces outbound calls through a [`RateGate`] shared
/// across every symbol and every reconnect (the gate's state persists in
/// `run`'s loop, so back-to-back backfills after successive reconnects still
/// respect the minimum interval).
pub struct RestBackfiller {
    /// The SDK's stock data client. Used through its SINGLE-PAGE accessor
    /// (`trades_for_symbol_page`, added in 0.3.1) rather than
    /// `trades_for_symbol`: the latter follows `next_page_token` internally
    /// with no seam between requests, which would bypass `gate` below and
    /// remove the MAX_PAGES cap.
    data: alpaca_rs_client::data::stock::StockHistoricalDataClient,
    gate: RateGate,
    limit: u32,
    /// The stream's feed: requested explicitly and stamped on every trade, so
    /// a filled gap is the same tape, under the same `Source`, as the stream.
    feed: EquityFeed,
}

impl RestBackfiller {
    pub fn new(
        base_url: String,
        api_key: String,
        api_secret: String,
        min_interval: Duration,
        feed: EquityFeed,
    ) -> Self {
        let data = alpaca_rs_client::data::stock::StockHistoricalDataClient::with_base_url(
            alpaca_rs_client::rest::Credentials::Key {
                key_id: api_key,
                secret_key: api_secret,
            },
            base_url.trim_end_matches('/'),
        )
        .expect("alpaca-rs-client rejects only a malformed base URL, which config validates");
        Self {
            data,
            gate: RateGate::new(min_interval),
            limit: PAGE_LIMIT,
            feed,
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
            // Paced BEFORE every request, including page 2..n. This is the
            // reason the single-page accessor exists: `trades_for_symbol`
            // would issue those follow-ups itself, behind this gate's back.
            self.gate.wait().await;

            let mut req = alpaca_rs_client::data::requests::TradesRequest::new([alpaca_symbol]);
            req.start = Some(ns_to_utc(start_ns));
            req.end = Some(ns_to_utc(end_ns));
            req.limit = Some(self.limit);
            req.page_token = page_token.clone();
            req.feed = Some(self.feed.data_feed());
            metrics::counter!(M_BACKFILL_REQUESTS).increment(1);

            let page = self
                .data
                .trades_for_symbol_page(alpaca_symbol, &req)
                .await
                .inspect_err(|_| {
                    metrics::counter!(M_BACKFILL_ERRORS).increment(1);
                })
                .context("backfill REST request failed")?;

            for t in &page.trades {
                // Prices are `Decimal` on the SDK's REST models since 0.3.0, so
                // this is a formatting step, not a parse — no f64 anywhere.
                let trade = match normalize_rest_trade(
                    t,
                    alpaca_symbol,
                    registry,
                    now_unix_ns(),
                    self.feed.source() as i32,
                ) {
                    Some(v) => v,
                    None => {
                        metrics::counter!(M_BACKFILL_ERRORS).increment(1);
                        continue;
                    }
                };
                match producer.send(&trade).await {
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

            // An EMPTY token means "no more pages", not "page ''". The SDK's
            // own paginator filters it, which is evidence Alpaca really sends
            // it; without this the loop would keep asking until MAX_PAGES.
            page_token = page.next_page_token.clone().filter(|t| !t.is_empty());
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
}
