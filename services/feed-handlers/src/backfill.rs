//! REST gap backfill: once a reconnect has authenticated and re-subscribed,
//! fetch the trades printed while the feed was away via Alpaca's REST trades
//! endpoint, and produce them onto `md.trades.v1` before the new session's
//! first live frame.
//!
//! Alpaca trade ids aren't a dense per-symbol sequence, so gaps are detected
//! by DISCONNECT WINDOW, not per-trade seq. [`GapTracker`] holds, per
//! instrument, the newest print seen (its timestamp and the ids AT that
//! timestamp); the window is `[that timestamp, re-subscribed]`.
//!
//! Exactly-once at both edges matters here, not just in storage: `md_trades`
//! dedupes on its unique key, but the bar aggregator folds every trade it is
//! given, so a duplicate inflates a bar's volume (#110).
//! - Start: Alpaca's `start` is INCLUSIVE, so the page repeats the print(s) at
//!   the window start; ids already seen at that timestamp are skipped.
//! - End: the window runs to the moment the new session is subscribed, so the
//!   sleep and the handshake are covered. A print both fetched and then
//!   delivered live is produced once: the live copy is dropped.
//! - Retries: the window is only fetched after a SUCCESSFUL reconnect, and
//!   backfilled prints advance the tracker, so a failed reconnect never
//!   re-emits a growing window.
//!
//! A minute the consolidator already emitted while the feed was away refuses
//! the late trades on the bus (#88), so the live bar published then stays as it
//! was. The stored bar does not: the consolidator rebuilds it from md_trades,
//! which keeps every backfilled print (`corrections::rebuild_late`, BACKLOG
//! `F-36`).
//!
//! Armed by `BACKFILL_ENABLED` (off unless set; the devbox overlay sets it for
//! its SIP stream, `F-36`).
//!
//! Pacing: outbound REST calls go through a [`RateGate`] (LESSONS §4 — pace
//! client-side; an SDK 429-retry hang is worse than waiting for a slot).

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use anyhow::Context;
use tracing::warn;

use crate::config::EquityFeed;
use crate::publish::{Kind, Publisher, M_BACKFILL_ERRORS, M_BACKFILL_TRADES};
use common::rate::RateGate;
use common::time::now_unix_ns;
use marketdata::alpaca::{normalize_rest_trade_with, Resolver};

const M_BACKFILL_REQUESTS: &str = "feed_backfill_requests_total";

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

/// A print's identity within an instrument and instant: `(exchange, trade id)`.
/// Alpaca documents a trade id as "Trade ID sent by the exchange", with no
/// wider uniqueness, so two exchanges can print the same id in the same
/// nanosecond and both are real (#155 review).
type PrintId = (String, u64);

/// The newest print seen for one instrument: its timestamp and every print at it.
#[derive(Debug, Default)]
struct Edge {
    ts_event_ns: i64,
    prints: HashSet<PrintId>,
}

/// What the feed has seen, per instrument, for sizing and de-duplicating the
/// disconnect-window backfill. See the module docs.
///
/// `seq` 0 means the vendor gave no usable id (`marketdata::alpaca`), so it is
/// never treated as "already seen": two id-less prints are not the same print.
#[derive(Debug, Default)]
pub struct GapTracker {
    newest: HashMap<String, Edge>,
    /// Prints the latest backfill produced, so their live copies can be dropped.
    backfilled: HashMap<String, HashSet<PrintId>>,
}

impl GapTracker {
    fn observe(&mut self, instrument_id: &str, ts_event_ns: i64, exchange: &str, seq: u64) {
        let edge = self.newest.entry(instrument_id.to_string()).or_default();
        if ts_event_ns > edge.ts_event_ns {
            edge.ts_event_ns = ts_event_ns;
            edge.prints.clear();
        }
        if ts_event_ns == edge.ts_event_ns && seq != 0 {
            edge.prints.insert((exchange.to_string(), seq));
        }
    }

    /// A live trade: `false` when the latest backfill already produced it.
    /// Every admitted trade moves the edge, whether or not it then produces —
    /// the edge is what the feed has SEEN, not what the bus confirmed.
    pub fn admit_live(
        &mut self,
        instrument_id: &str,
        ts_event_ns: i64,
        exchange: &str,
        seq: u64,
    ) -> bool {
        let already = seq != 0
            && self
                .backfilled
                .get_mut(instrument_id)
                .is_some_and(|ids| ids.remove(&(exchange.to_string(), seq)));
        if already {
            return false;
        }
        self.observe(instrument_id, ts_event_ns, exchange, seq);
        true
    }

    /// The start of an instrument's backfill window, or `None` when nothing
    /// has been seen for it yet (there is no gap to measure from).
    pub fn window_start(&self, instrument_id: &str) -> Option<i64> {
        self.newest.get(instrument_id).map(|e| e.ts_event_ns)
    }

    /// Start a new backfill: forget which ids the previous one produced.
    pub fn begin_backfill(&mut self) {
        self.backfilled.clear();
    }

    /// A backfilled trade: `false` when the feed already saw it (the inclusive
    /// window start repeats the edge print, or it is older than the edge).
    pub fn admit_backfilled(
        &mut self,
        instrument_id: &str,
        ts_event_ns: i64,
        exchange: &str,
        seq: u64,
    ) -> bool {
        let print = (exchange.to_string(), seq);
        if let Some(edge) = self.newest.get(instrument_id) {
            let seen = ts_event_ns < edge.ts_event_ns
                || (ts_event_ns == edge.ts_event_ns && seq != 0 && edge.prints.contains(&print));
            if seen {
                return false;
            }
        }
        self.observe(instrument_id, ts_event_ns, exchange, seq);
        if seq != 0 {
            self.backfilled
                .entry(instrument_id.to_string())
                .or_default()
                .insert(print);
        }
        true
    }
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

    /// Backfill trades for `alpaca_symbol` over `[start_ns, end_ns]` (Alpaca's
    /// bounds are inclusive; `tracker` drops what the feed already saw),
    /// paging until Alpaca stops returning a `next_page_token`. Each page is
    /// normalized through the same `parse_rest_trades` the offline tests
    /// cover, then queued onto `md.trades.v1` without waiting for the broker
    /// (`publish.rs`; the live socket is not being read meanwhile). Returns
    /// the count queued; the broker's answers land in the backfill counters.
    /// A malformed element within an otherwise-valid
    /// page is warned+counted, not fatal; a request/parse failure aborts the
    /// remaining pages for this symbol and returns `Err` (the caller logs and
    /// moves on to the next symbol — one symbol's backfill failure must not
    /// block the others).
    ///
    /// `deadline` bounds a followed equity's backfill (DECISIONS 23): no new
    /// page is asked for past it, and the window is truncated as at
    /// `MAX_PAGES`. A registry symbol passes `None` and pages as before.
    #[allow(clippy::too_many_arguments)]
    pub async fn backfill_symbol(
        &mut self,
        alpaca_symbol: &str,
        start_ns: i64,
        end_ns: i64,
        resolver: Resolver<'_>,
        deadline: Option<tokio::time::Instant>,
        publisher: &Publisher,
        tracker: &mut GapTracker,
    ) -> anyhow::Result<u64> {
        let mut produced: u64 = 0;
        let mut page_token: Option<String> = None;
        for _ in 0..MAX_PAGES {
            if deadline.is_some_and(|d| tokio::time::Instant::now() >= d) {
                warn!(symbol = %alpaca_symbol, "backfill stopped at the followed symbols' budget; window truncated");
                metrics::counter!(M_BACKFILL_ERRORS).increment(1);
                return Ok(produced);
            }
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
                let trade = match normalize_rest_trade_with(
                    t,
                    alpaca_symbol,
                    resolver,
                    now_unix_ns(),
                    self.feed.source() as i32,
                ) {
                    Some(v) => v,
                    None => {
                        metrics::counter!(M_BACKFILL_ERRORS).increment(1);
                        continue;
                    }
                };
                if !tracker.admit_backfilled(
                    &trade.instrument_id,
                    trade.ts_event_ns,
                    &trade.exchange,
                    trade.seq,
                ) {
                    continue;
                }
                if publisher.publish(&trade, Kind::Backfilled).await {
                    produced += 1;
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

    const I: &str = "AAPL.US";
    const V: &str = "V";

    #[test]
    fn nothing_seen_means_no_window() {
        let t = GapTracker::default();
        assert_eq!(t.window_start(I), None);
    }

    #[test]
    fn the_window_starts_at_the_newest_print_seen() {
        let mut t = GapTracker::default();
        assert!(t.admit_live(I, 100, V, 1));
        assert!(t.admit_live(I, 300, V, 3));
        assert!(t.admit_live(I, 200, V, 2)); // out of order: admitted, edge stays
        assert_eq!(t.window_start(I), Some(300));
        assert_eq!(t.window_start("SPY.US"), None);
    }

    /// #110: Alpaca's `start` is inclusive, so the first backfill page repeats
    /// the edge print. It used to be produced a second time.
    #[test]
    fn the_inclusive_start_does_not_duplicate_the_edge_print() {
        let mut t = GapTracker::default();
        t.admit_live(I, 500, V, 50);
        t.begin_backfill();
        assert!(!t.admit_backfilled(I, 500, V, 50), "edge print repeated");
        assert!(
            t.admit_backfilled(I, 500, V, 51),
            "another print at the same instant is new"
        );
        assert!(t.admit_backfilled(I, 600, V, 52));
    }

    /// A print fetched by REST and then delivered by the new session is
    /// produced once.
    #[test]
    fn a_backfilled_print_delivered_live_is_dropped_once() {
        let mut t = GapTracker::default();
        t.admit_live(I, 500, V, 50);
        t.begin_backfill();
        assert!(t.admit_backfilled(I, 700, V, 70));
        assert!(!t.admit_live(I, 700, V, 70));
        assert!(t.admit_live(I, 800, V, 80));
    }

    /// #110: backfilled prints advance the edge, so the next window starts
    /// after them instead of re-fetching (and re-emitting) them.
    #[test]
    fn backfilled_prints_advance_the_next_window() {
        let mut t = GapTracker::default();
        t.admit_live(I, 500, V, 50);
        t.begin_backfill();
        t.admit_backfilled(I, 900, V, 90);
        assert_eq!(t.window_start(I), Some(900));
        t.begin_backfill();
        assert!(!t.admit_backfilled(I, 900, V, 90));
    }

    /// #155 review: the same id at the same instant on ANOTHER exchange is a
    /// different print, and must reach the bus.
    #[test]
    fn the_same_id_on_another_exchange_is_a_different_print() {
        let mut t = GapTracker::default();
        t.admit_live(I, 500, V, 50);
        t.begin_backfill();
        assert!(t.admit_backfilled(I, 500, "N", 50), "N's id 50 is new");
        assert!(!t.admit_backfilled(I, 500, V, 50), "V's id 50 was seen");
        assert!(t.admit_backfilled(I, 700, "N", 70));
        assert!(
            t.admit_live(I, 700, V, 70),
            "V's live 70 is not N's backfilled 70"
        );
        assert!(!t.admit_live(I, 700, "N", 70));
    }

    /// Id 0 is "no usable id", not an identity.
    #[test]
    fn id_less_prints_are_never_deduplicated() {
        let mut t = GapTracker::default();
        t.admit_live(I, 500, V, 0);
        t.begin_backfill();
        assert!(t.admit_backfilled(I, 500, V, 0));
        assert!(t.admit_live(I, 600, V, 0));
    }
}
