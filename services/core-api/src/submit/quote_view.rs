//! The quote an order is judged against, for the order path and for the
//! ticket (operator request, 2026-10-09: "it doesn't surface the bid/ask
//! spread and current prices on the buy/sell screen").
//!
//! [`risk_quote`] is the one place the risk engine's touch is chosen: Alpaca's
//! REST latest quote and the gateway's last-value cache, whichever was
//! observed later ([`quote_cache::freshest`]). The order path
//! (`http::build_market_context`) and `GET /market/quote/{instrument_id}` both
//! call it, so the ticket shows the same bid and ask the risk check will use,
//! not a second opinion.
//!
//! The route is a read. It places, cancels and changes nothing. Its broker
//! call goes through the same pacing gate as orders, so its answers are
//! cached for [`QuoteViewConfig::ttl`] (5 s by default) and shared by every
//! caller. With one ticket open that is at most one paced call per instrument
//! per 5 s. The latest stored 1m close rides along as the "last" price. It
//! comes from the marketdata database, with no broker call.
//!
//! The answer names its tapes (operator, 2026-10-09: "does it show realtime
//! updates for the sip feed?"): which feed the broker quote was asked from
//! (`ALPACA_QUOTE_FEED`, see [`crate::submit::alpaca::parse_equity_quote_feed`]),
//! the quote's exchange codes as Alpaca sent them, and which source wrote the
//! last close. The ticket labels from these, not from configuration it
//! cannot see.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::{Extension, Json};
use contracts::registry::AssetClass;
use rust_decimal::Decimal;
use serde::Serialize;
use tokio::sync::Mutex;

use crate::risk::context::Touch;
use crate::submit::alpaca::QuoteMeta;
use crate::submit::http::SubmitState;
use crate::submit::quote_cache;

/// Where [`risk_quote`]'s touch came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuoteSource {
    /// Alpaca's REST latest quote.
    Broker,
    /// The gateway's last-value cache (`lvc:quote:{id}`), fed by the
    /// platform's own market-data stream.
    Stream,
}

impl QuoteSource {
    pub fn as_str(self) -> &'static str {
        match self {
            QuoteSource::Broker => "broker",
            QuoteSource::Stream => "stream",
        }
    }
}

/// The touch the risk engine prices an order against, and what became of
/// each read.
#[derive(Debug, Clone)]
pub struct RiskQuote {
    pub touch: Option<Touch>,
    pub source: Option<QuoteSource>,
    /// The REST read failed, as opposed to answering "no quote".
    pub broker_error: bool,
    /// The instrument has no Alpaca venue symbol, so there was nothing to ask.
    pub no_venue: bool,
    /// The feed the REST quote came from: `sip` or `iex` when equities are
    /// pinned, `crypto` for a crypto pair, `None` for an equity on the
    /// account's default tape, including one the pinned feed was refused for.
    pub broker_feed: Option<&'static str>,
    /// The pinned feed Alpaca refused for this read, so the account default
    /// answered instead (`TradingClient::latest_quote_detailed`).
    pub broker_feed_refused: Option<&'static str>,
    /// The REST quote's exchange codes. Empty when there was no REST quote.
    pub broker_meta: QuoteMeta,
}

/// Choose the risk engine's quote for `instrument_id`. This is the same reads
/// in the same order the order path always made: one paced REST latest quote,
/// then the cache, then [`quote_cache::freshest`]. A REST error degrades to no
/// REST quote and never fails the caller.
pub async fn risk_quote(st: &SubmitState, instrument_id: &str) -> RiskQuote {
    let inst_owned = st.registry.instrument(instrument_id);
    let inst = inst_owned.as_deref();
    let asset_class = inst.map(|i| i.asset_class).unwrap_or(AssetClass::UsEquity);
    let alpaca_symbol = inst.and_then(|i| i.venues.get("alpaca").map(|v| v.symbol.clone()));

    let mut broker_error = false;
    let (rest_quote, broker_meta) = match &alpaca_symbol {
        Some(sym) => match st.client.latest_quote_detailed(sym, asset_class).await {
            Ok(Some((touch, meta))) => (Some(touch), meta),
            Ok(None) => (None, QuoteMeta::default()),
            Err(e) => {
                tracing::warn!(error = %e, "latest_quote failed; degrading to no-quote");
                broker_error = true;
                (None, QuoteMeta::default())
            }
        },
        None => (None, QuoteMeta::default()),
    };
    let (broker_feed, broker_feed_refused) = match asset_class {
        AssetClass::Crypto => (Some("crypto"), None),
        _ if broker_meta.pinned_feed_refused => (None, st.client.equity_quote_feed()),
        _ => (st.client.equity_quote_feed(), None),
    };
    // Alpaca's REST latest-quote publishes in bursts — measured on crypto at a
    // 6.6s median and a 43.8s maximum, over the 30s freshness gate in 5 of 30
    // samples — while this platform's own feed handlers keep a sub-second quote
    // in the gateway's last-value cache. Take whichever observation is actually
    // more recent; the cache can only improve the quote, never degrade it
    // (see `submit::quote_cache`).
    let cached_quote = match (&st.quote_cache, inst) {
        (Some(conn), Some(_)) => quote_cache::read(conn, instrument_id).await,
        _ => None,
    };
    let source = match (&rest_quote, &cached_quote) {
        (Some(r), Some(c)) if c.ts_ns > r.ts_ns => Some(QuoteSource::Stream),
        (Some(_), _) => Some(QuoteSource::Broker),
        (None, Some(_)) => Some(QuoteSource::Stream),
        (None, None) => None,
    };
    RiskQuote {
        touch: quote_cache::freshest(rest_quote, cached_quote),
        source,
        broker_error,
        no_venue: alpaca_symbol.is_none(),
        broker_feed,
        broker_feed_refused,
        broker_meta,
    }
}

/// `GET /market/quote/{instrument_id}`. Money is decimal strings at the wire
/// scale. Every field is JSON `null` when unknown, never zero.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MarketQuoteView {
    pub instrument_id: String,
    /// When this answer was built. A cached answer keeps its own time.
    pub checked_at_ns: i64,
    pub bid: Option<String>,
    pub ask: Option<String>,
    /// The quote's own time (exchange or broker), not when it was read.
    pub quote_ts_ns: Option<i64>,
    /// `broker` or `stream`: which read won (see [`QuoteSource`]).
    pub quote_source: Option<&'static str>,
    /// Why there is no quote: `broker_error`, `no_quote` or `no_venue`.
    pub quote_unavailable: Option<&'static str>,
    /// The feed a `broker` quote was asked from: `sip`, `iex` or `crypto`.
    /// `null` for a `stream` quote, and for an equity on the account's default
    /// tape (`ALPACA_QUOTE_FEED` unset).
    pub quote_feed: Option<&'static str>,
    /// The pinned feed Alpaca refused for a `broker` quote (`sip`), which then
    /// came from the account's default feed, so `quote_feed` is `null`.
    pub quote_feed_refused: Option<&'static str>,
    /// A `broker` quote's bid and ask exchange codes, verbatim from Alpaca
    /// (`bx`/`ax`; `V` is IEX). `null` when Alpaca sent none (crypto) or the
    /// quote is a `stream` one.
    pub bid_exchange: Option<String>,
    pub ask_exchange: Option<String>,
    /// The newest stored 1m bar close within a week (`md_bars_1m`).
    pub last_close: Option<String>,
    pub last_bar_open_ns: Option<i64>,
    /// Why there is no last close: `no_marketdata`, `none_recent` or
    /// `read_failed`.
    pub last_unavailable: Option<&'static str>,
    /// Which source wrote the last close: `sip`, `iex`, another
    /// [`source_name`], or the stored number as text if it is one this build
    /// does not know.
    pub last_source: Option<String>,
}

/// The newest stored 1m bar within [`MAX_BAR_PRICE_AGE_SECS`] of now.
///
/// [`MAX_BAR_PRICE_AGE_SECS`]: crate::submit::gap_check::MAX_BAR_PRICE_AGE_SECS
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastBar {
    pub close: Decimal,
    pub ts_open_ns: i64,
    /// `md_bars_1m.source`, a `contracts` market `Source` number.
    pub source: i16,
}

/// A stored `Source` number as the short name the ticket shows.
pub fn source_name(source: i16) -> String {
    use contracts::proto::market::Source;
    match Source::try_from(i32::from(source)) {
        Ok(Source::AlpacaSip) => "sip".into(),
        Ok(Source::AlpacaIex) => "iex".into(),
        Ok(Source::AlpacaCrypto) => "alpaca_crypto".into(),
        Ok(Source::Massive) => "massive".into(),
        Ok(Source::Coinbase) => "coinbase".into(),
        Ok(Source::Binance) => "binance".into(),
        Ok(Source::Kraken) => "kraken".into(),
        Ok(Source::Synth) => "synth".into(),
        Ok(Source::Replay) => "replay".into(),
        Ok(Source::Unspecified) | Err(_) => source.to_string(),
    }
}

/// The newest 1m close for one instrument at or after `$2`, with the source
/// that wrote it. Where two sources wrote the same minute, the lower `Source`
/// number wins, so SIP (1) is preferred to IEX (9) and the answer does not
/// flip between reads. The bound is computed in Rust and bound as a value,
/// never `now()`, as in [`crate::submit::gap_check::Q_LAST_BAR_CLOSES`]
/// (BACKLOG `F-17`).
pub const Q_LAST_BAR: &str = "SELECT close, ts_open_ns, source
       FROM md_bars_1m
      WHERE instrument_id = $1
        AND ts_open >= $2::timestamptz
      ORDER BY ts_open DESC, source ASC
      LIMIT 1";

pub async fn last_bar(
    md: &sqlx::PgPool,
    instrument_id: &str,
    now_ns: i64,
) -> Result<Option<LastBar>, sqlx::Error> {
    use sqlx::Row;
    let lo = chrono::DateTime::from_timestamp_nanos(now_ns)
        - chrono::Duration::seconds(crate::submit::gap_check::MAX_BAR_PRICE_AGE_SECS);
    let row = sqlx::query(Q_LAST_BAR)
        .bind(instrument_id)
        .bind(lo)
        .fetch_optional(md)
        .await?;
    row.map(|r| {
        Ok(LastBar {
            close: r.try_get("close")?,
            ts_open_ns: r.try_get("ts_open_ns")?,
            source: r.try_get("source")?,
        })
    })
    .transpose()
}

/// Build the view. A pure function, so the route's mapping is testable
/// without a broker.
pub fn view(
    instrument_id: &str,
    q: &RiskQuote,
    last: Result<Option<LastBar>, &'static str>,
    now_ns: i64,
) -> MarketQuoteView {
    let quote_unavailable = match (&q.touch, q.no_venue, q.broker_error) {
        (Some(_), _, _) => None,
        (None, true, _) => Some("no_venue"),
        (None, false, true) => Some("broker_error"),
        (None, false, false) => Some("no_quote"),
    };
    let (last_close, last_bar_open_ns, last_unavailable, last_source) = match last {
        Ok(Some(b)) => (
            Some(b.close.to_string()),
            Some(b.ts_open_ns),
            None,
            Some(source_name(b.source)),
        ),
        Ok(None) => (None, None, Some("none_recent"), None),
        Err(why) => (None, None, Some(why), None),
    };
    // Tape facts describe the broker's quote, so they ride only when it is the
    // one shown.
    let broker_shown = q.touch.is_some() && q.source == Some(QuoteSource::Broker);
    let meta = |f: &Option<String>| f.clone().filter(|_| broker_shown);
    MarketQuoteView {
        instrument_id: instrument_id.to_string(),
        checked_at_ns: now_ns,
        bid: q.touch.as_ref().map(|t| t.bid.to_string()),
        ask: q.touch.as_ref().map(|t| t.ask.to_string()),
        quote_ts_ns: q.touch.as_ref().map(|t| t.ts_ns),
        quote_source: q.touch.as_ref().and(q.source).map(QuoteSource::as_str),
        quote_unavailable,
        quote_feed: q.broker_feed.filter(|_| broker_shown),
        quote_feed_refused: q.broker_feed_refused.filter(|_| broker_shown),
        bid_exchange: meta(&q.broker_meta.bid_exchange),
        ask_exchange: meta(&q.broker_meta.ask_exchange),
        last_close,
        last_bar_open_ns,
        last_unavailable,
        last_source,
    }
}

/// How long an answer is shared before the broker is asked again.
#[derive(Debug, Clone, Copy)]
pub struct QuoteViewConfig {
    pub ttl: Duration,
}

impl QuoteViewConfig {
    /// `QUOTE_VIEW_CACHE_MS`, default 5000. Read once at boot. Below 1000 is
    /// raised to 1000, so a typo cannot turn every ticket refresh into a paced
    /// broker call that queues ahead of orders.
    pub fn from_env() -> Self {
        let ms = std::env::var("QUOTE_VIEW_CACHE_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(5_000)
            .max(1_000);
        Self {
            ttl: Duration::from_millis(ms),
        }
    }
}

/// Answers shared by every caller, per instrument, for [`QuoteViewConfig::ttl`].
/// One lock is held across the reads, so N tabs make one broker call, not N.
/// The cost is that a miss which retries (the SDK backs off on a 5xx) delays
/// every quote caller behind it, including a fresh hit for another
/// instrument, by up to a few seconds. That is acceptable for a display read.
/// The order path never takes this lock.
pub struct QuoteViewCache {
    ttl: Duration,
    entries: Mutex<HashMap<String, (Instant, MarketQuoteView)>>,
}

impl QuoteViewCache {
    pub fn new(cfg: QuoteViewConfig) -> Self {
        Self {
            ttl: cfg.ttl,
            entries: Mutex::new(HashMap::new()),
        }
    }
}

/// The instruments a quote can be asked for: the registry's, or a synthetic
/// `SYM.US` equity the registry resolves (DECISIONS 20).
fn known(st: &SubmitState, instrument_id: &str) -> bool {
    st.registry.instrument(instrument_id).is_some()
}

pub async fn market_quote(
    State(st): State<SubmitState>,
    Extension(cache): Extension<std::sync::Arc<QuoteViewCache>>,
    Path(instrument_id): Path<String>,
) -> axum::response::Response {
    if !known(&st, &instrument_id) {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "unknown_instrument" })),
        )
            .into_response();
    }
    let mut entries = cache.entries.lock().await;
    if let Some((at, v)) = entries.get(&instrument_id) {
        if at.elapsed() < cache.ttl {
            return Json(v.clone()).into_response();
        }
    }
    let q = risk_quote(&st, &instrument_id).await;
    let now_ns = common::time::now_unix_ns();
    let last = match &st.marketdata_pool {
        None => Err("no_marketdata"),
        Some(md) => match tokio::time::timeout(
            crate::submit::gap_check::BAR_READ_TIMEOUT,
            last_bar(md, &instrument_id, now_ns),
        )
        .await
        {
            Ok(Ok(bar)) => Ok(bar),
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "market quote: last bar read failed");
                Err("read_failed")
            }
            Err(_) => {
                tracing::warn!("market quote: last bar read timed out");
                Err("read_failed")
            }
        },
    };
    let v = view(&instrument_id, &q, last, now_ns);
    entries.insert(instrument_id, (Instant::now(), v.clone()));
    Json(v).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn quoted(source: QuoteSource) -> RiskQuote {
        RiskQuote {
            touch: Some(Touch {
                bid: d("334.60"),
                ask: d("334.64"),
                ts_ns: 1_000,
            }),
            source: Some(source),
            broker_error: false,
            no_venue: false,
            broker_feed: Some("sip"),
            broker_feed_refused: None,
            broker_meta: QuoteMeta {
                bid_exchange: Some("Q".into()),
                ask_exchange: Some("Q".into()),
                pinned_feed_refused: false,
            },
        }
    }

    fn bar(close: &str, ts_open_ns: i64, source: i16) -> LastBar {
        LastBar {
            close: d(close),
            ts_open_ns,
            source,
        }
    }

    #[test]
    fn a_quote_and_a_last_close_pass_through_at_their_scale() {
        let v = view(
            "AAPL.US",
            &quoted(QuoteSource::Broker),
            Ok(Some(bar("334.581", 900, 9))),
            2_000,
        );
        let j = serde_json::to_value(&v).unwrap();
        assert_eq!(j["bid"], "334.60");
        assert_eq!(j["ask"], "334.64");
        assert_eq!(j["quote_ts_ns"], 1_000);
        assert_eq!(j["quote_source"], "broker");
        assert!(j["quote_unavailable"].is_null());
        assert_eq!(j["last_close"], "334.581");
        assert_eq!(j["last_bar_open_ns"], 900);
        assert!(j["last_unavailable"].is_null());
        assert_eq!(j["last_source"], "iex");
        assert_eq!(j["checked_at_ns"], 2_000);
        assert_eq!(j["quote_feed"], "sip");
        assert_eq!(j["bid_exchange"], "Q");
        assert_eq!(j["ask_exchange"], "Q");
        assert_eq!(
            view("BTC-USD.X", &quoted(QuoteSource::Stream), Ok(None), 0).quote_source,
            Some("stream")
        );
    }

    /// The tape facts describe the broker's quote. When the stream's quote is
    /// the one shown they would mislabel it, so they are null.
    #[test]
    fn a_stream_quote_carries_no_broker_tape() {
        let v = view("BTC-USD.X", &quoted(QuoteSource::Stream), Ok(None), 0);
        assert_eq!(v.quote_feed, None);
        assert_eq!(v.bid_exchange, None);
        assert_eq!(v.ask_exchange, None);
        // An unpinned equity says nothing about its tape, rather than guessing.
        let mut q = quoted(QuoteSource::Broker);
        q.broker_feed = None;
        assert_eq!(view("AAPL.US", &q, Ok(None), 0).quote_feed, None);
        // A refused pin is named, and the quote is not claimed for it.
        q.broker_feed_refused = Some("sip");
        let v = view("AAPL.US", &q, Ok(None), 0);
        assert_eq!((v.quote_feed, v.quote_feed_refused), (None, Some("sip")));
        let mut s = q.clone();
        s.source = Some(QuoteSource::Stream);
        assert_eq!(view("AAPL.US", &s, Ok(None), 0).quote_feed_refused, None);
    }

    #[test]
    fn a_stored_source_number_is_named() {
        assert_eq!(source_name(1), "sip");
        assert_eq!(source_name(9), "iex");
        assert_eq!(source_name(2), "alpaca_crypto");
        assert_eq!(source_name(4), "coinbase");
        // Unknown or unspecified is the number, never a guess.
        assert_eq!(source_name(0), "0");
        assert_eq!(source_name(42), "42");
        let v = view(
            "AAPL.US",
            &quoted(QuoteSource::Broker),
            Ok(Some(bar("1", 0, 1))),
            0,
        );
        assert_eq!(v.last_source.as_deref(), Some("sip"));
    }

    /// Unknown is null with a reason, never a zero price.
    #[test]
    fn no_quote_says_why_and_never_zero() {
        let none = |broker_error, no_venue| RiskQuote {
            touch: None,
            source: None,
            broker_error,
            no_venue,
            broker_feed: Some("sip"),
            broker_feed_refused: None,
            broker_meta: QuoteMeta {
                bid_exchange: Some("V".into()),
                ask_exchange: Some("V".into()),
                pinned_feed_refused: false,
            },
        };
        for (q, why) in [
            (none(true, false), "broker_error"),
            (none(false, false), "no_quote"),
            (none(false, true), "no_venue"),
        ] {
            let v = view("AAPL.US", &q, Err("no_marketdata"), 0);
            assert_eq!(v.quote_unavailable, Some(why));
            let j = serde_json::to_value(&v).unwrap();
            for k in [
                "bid",
                "ask",
                "quote_ts_ns",
                "quote_source",
                "quote_feed",
                "quote_feed_refused",
                "bid_exchange",
                "ask_exchange",
                "last_close",
                "last_source",
            ] {
                assert!(j[k].is_null(), "{k}");
            }
            assert_eq!(j["last_unavailable"], "no_marketdata");
        }
        assert_eq!(
            view("AAPL.US", &quoted(QuoteSource::Broker), Ok(None), 0).last_unavailable,
            Some("none_recent")
        );
    }

    #[test]
    fn the_cache_window_has_a_floor() {
        std::env::set_var("QUOTE_VIEW_CACHE_MS", "10");
        assert_eq!(
            QuoteViewConfig::from_env().ttl,
            Duration::from_millis(1_000)
        );
        std::env::set_var("QUOTE_VIEW_CACHE_MS", "7000");
        assert_eq!(
            QuoteViewConfig::from_env().ttl,
            Duration::from_millis(7_000)
        );
        std::env::remove_var("QUOTE_VIEW_CACHE_MS");
        assert_eq!(
            QuoteViewConfig::from_env().ttl,
            Duration::from_millis(5_000)
        );
    }
}
