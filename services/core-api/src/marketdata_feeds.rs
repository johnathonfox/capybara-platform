//! `GET /marketdata/feeds` (gap #59): what each market-data feed actually
//! STORED recently, per (stream, source, instrument): feed -> bus ->
//! consolidator -> Timescale. Deployment-wide, not account data; no prices.
//!
//! The expected set is not here: it is feed-handlers' own arming report
//! (`GET /feeds`, gap #56), joined in the UI, so nothing parses
//! feed-handlers' env a second time (F-15).
//!
//! Every hypertable predicate is bounded by values computed in Rust and
//! bound as parameters, never `now()`: a STABLE expression there defeats
//! chunk exclusion (the `F-17` convention in `consolidator::corrections`).
//! A lazy pool of two connections, separate from the risk path's, so a late
//! or missing Timescale never blocks boot, and a 10s cache so N open tabs
//! cost one read. A failed read is a 503, never an empty "nothing stored".

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::{extract::State, http::StatusCode, response::IntoResponse, routing::get, Json, Router};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{postgres::PgPoolOptions, PgPool, Row};

/// How long an answer is reused.
const CACHE_TTL: Duration = Duration::from_secs(10);
/// A read that takes longer is a failed read.
const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// Slack below the event-time bound: a delayed tape and vendor clock skew
/// still land inside it, while chunk exclusion keeps working.
const EVENT_SLACK: Duration = Duration::from_secs(20 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MarketdataFeedsConfig {
    pub window: Duration,
    pub bar_lookback: Duration,
}

impl MarketdataFeedsConfig {
    /// `FEED_STATUS_WINDOW_SECS` (900) and `FEED_STATUS_BAR_LOOKBACK_SECS`
    /// (345600, four days: a long weekend's last live bar), strictly parsed.
    pub fn from_env() -> anyhow::Result<Self> {
        Ok(Self {
            window: secs("FEED_STATUS_WINDOW_SECS", 900)?,
            bar_lookback: secs("FEED_STATUS_BAR_LOOKBACK_SECS", 345_600)?,
        })
    }
}

fn secs(var: &str, default: u64) -> anyhow::Result<Duration> {
    match std::env::var(var) {
        Ok(raw) if !raw.trim().is_empty() => {
            let n: u64 = raw
                .trim()
                .parse()
                .map_err(|_| anyhow::anyhow!("{var} is not a whole number of seconds"))?;
            anyhow::ensure!(n > 0, "{var} must be above 0");
            Ok(Duration::from_secs(n))
        }
        _ => Ok(Duration::from_secs(default)),
    }
}

type Cached = Arc<tokio::sync::Mutex<Option<(Instant, Arc<FeedStatusDoc>)>>>;

#[derive(Clone)]
pub struct MarketdataFeedsState {
    md: PgPool,
    cfg: MarketdataFeedsConfig,
    cache: Cached,
}

impl MarketdataFeedsState {
    pub fn new(md: PgPool, cfg: MarketdataFeedsConfig) -> Self {
        Self {
            md,
            cfg,
            cache: Arc::new(tokio::sync::Mutex::new(None)),
        }
    }

    /// The marketdata database, lazily: never touched until a read.
    pub fn lazy_pool() -> PgPool {
        PgPoolOptions::new()
            .max_connections(2)
            .acquire_timeout(Duration::from_secs(2))
            .connect_lazy_with(marketdata_store::build_options(
                &marketdata_store::PgConfig::from_env(),
            ))
    }
}

pub fn router(st: MarketdataFeedsState) -> Router {
    Router::new()
        .route("/marketdata/feeds", get(feeds_status))
        .with_state(st)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bounds {
    pub ev_lo: DateTime<Utc>,
    pub recv_lo_ns: i64,
    pub bar_lo: DateTime<Utc>,
}

/// The read's bounds from one clock reading.
pub fn bounds(now_ns: i64, window: Duration, bar_lookback: Duration) -> Bounds {
    let ns = |d: Duration| d.as_nanos() as i64;
    Bounds {
        ev_lo: DateTime::from_timestamp_nanos(now_ns - ns(window) - ns(EVENT_SLACK)),
        recv_lo_ns: now_ns - ns(window),
        bar_lo: DateTime::from_timestamp_nanos(now_ns - ns(bar_lookback)),
    }
}

/// Trades received in the window. Replacement rows written by a correction
/// (`replaces_seq`) are not feed traffic; amended originals are, and count.
pub const Q_TRADES: &str = "SELECT source, instrument_id, count(*)::bigint AS n, \
     max(ts_event_ns) AS last_event_ns, max(ts_recv_ns) AS last_recv_ns \
     FROM md_trades WHERE ts_event >= $1::timestamptz AND ts_recv_ns >= $2 \
     AND replaces_seq IS NULL GROUP BY 1, 2";
pub const Q_QUOTES: &str = "SELECT source, instrument_id, count(*)::bigint AS n, \
     max(ts_event_ns) AS last_event_ns, max(ts_recv_ns) AS last_recv_ns \
     FROM md_quotes WHERE ts_event >= $1::timestamptz AND ts_recv_ns >= $2 \
     GROUP BY 1, 2";
/// Live-built bars only: `tools/backfill` writes no `emitted_trade_count`.
pub const Q_BARS: &str = "SELECT instrument_id, source, max(ts_open_ns) AS last_open_ns \
     FROM md_bars_1m WHERE span = '1m' AND ts_open >= $1::timestamptz \
     AND emitted_trade_count IS NOT NULL GROUP BY 1, 2";
pub const Q_MID: &str = "SELECT instrument_id, count(*)::bigint AS n, max(ts_ns) AS last_ns \
     FROM md_crypto_mid WHERE ts >= $1::timestamptz AND ts_ns >= $2 GROUP BY 1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FeedRow {
    /// `trades` | `quotes` | `crypto_mid`.
    pub stream: &'static str,
    /// `market.v1.Source` name; `None` for the consolidator's mid.
    pub source: Option<String>,
    pub instrument_id: String,
    pub count_in_window: i64,
    pub last_event_ns: Option<i64>,
    pub last_recv_ns: Option<i64>,
    /// Trades rows only: the newest live-built 1m bar's open.
    pub last_bar_open_ns: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FeedStatusDoc {
    pub as_of_ns: i64,
    pub window_secs: u64,
    pub bar_lookback_secs: u64,
    pub rows: Vec<FeedRow>,
}

/// A source's wire name; an unknown one is its number, never dropped.
pub fn source_name(v: i16) -> String {
    contracts::proto::market::Source::try_from(v as i32)
        .map(|s| s.as_str_name().to_string())
        .unwrap_or_else(|_| v.to_string())
}

/// (source, instrument, count, last event, last recv).
pub type StreamRow = (i16, String, i64, Option<i64>, Option<i64>);

pub fn merge_rows(
    trades: Vec<StreamRow>,
    quotes: Vec<StreamRow>,
    bars: Vec<(String, i16, Option<i64>)>,
    mid: Vec<(String, i64, Option<i64>)>,
) -> Vec<FeedRow> {
    let mut out: BTreeMap<(&'static str, Option<String>, String), FeedRow> = BTreeMap::new();
    for (stream, rows) in [("trades", trades), ("quotes", quotes)] {
        for (source, id, n, ev, recv) in rows {
            let source = Some(source_name(source));
            out.insert(
                (stream, source.clone(), id.clone()),
                FeedRow {
                    stream,
                    source,
                    instrument_id: id,
                    count_in_window: n,
                    last_event_ns: ev,
                    last_recv_ns: recv,
                    last_bar_open_ns: None,
                },
            );
        }
    }
    for (id, source, open) in bars {
        let source = Some(source_name(source));
        out.entry(("trades", source.clone(), id.clone()))
            .or_insert(FeedRow {
                stream: "trades",
                source,
                instrument_id: id,
                count_in_window: 0,
                last_event_ns: None,
                last_recv_ns: None,
                last_bar_open_ns: None,
            })
            .last_bar_open_ns = open;
    }
    for (id, n, last) in mid {
        out.insert(
            ("crypto_mid", None, id.clone()),
            FeedRow {
                stream: "crypto_mid",
                source: None,
                instrument_id: id,
                count_in_window: n,
                last_event_ns: last,
                last_recv_ns: None,
                last_bar_open_ns: None,
            },
        );
    }
    out.into_values().collect()
}

fn stream_rows(rows: Vec<sqlx::postgres::PgRow>) -> Result<Vec<StreamRow>, sqlx::Error> {
    rows.iter()
        .map(|r| {
            Ok((
                r.try_get("source")?,
                r.try_get("instrument_id")?,
                r.try_get("n")?,
                r.try_get("last_event_ns")?,
                r.try_get("last_recv_ns")?,
            ))
        })
        .collect()
}

pub async fn read(pool: &PgPool, b: &Bounds) -> Result<Vec<FeedRow>, sqlx::Error> {
    let trades = sqlx::query(Q_TRADES)
        .bind(b.ev_lo)
        .bind(b.recv_lo_ns)
        .fetch_all(pool)
        .await?;
    let quotes = sqlx::query(Q_QUOTES)
        .bind(b.ev_lo)
        .bind(b.recv_lo_ns)
        .fetch_all(pool)
        .await?;
    let bars = sqlx::query(Q_BARS).bind(b.bar_lo).fetch_all(pool).await?;
    let mid = sqlx::query(Q_MID)
        .bind(b.ev_lo)
        .bind(b.recv_lo_ns)
        .fetch_all(pool)
        .await?;
    Ok(merge_rows(
        stream_rows(trades)?,
        stream_rows(quotes)?,
        bars.iter()
            .map(|r| {
                Ok((
                    r.try_get("instrument_id")?,
                    r.try_get("source")?,
                    r.try_get("last_open_ns")?,
                ))
            })
            .collect::<Result<_, sqlx::Error>>()?,
        mid.iter()
            .map(|r| {
                Ok((
                    r.try_get("instrument_id")?,
                    r.try_get("n")?,
                    r.try_get("last_ns")?,
                ))
            })
            .collect::<Result<_, sqlx::Error>>()?,
    ))
}

pub fn unavailable() -> axum::response::Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({ "error": "marketdata unavailable" })),
    )
        .into_response()
}

async fn feeds_status(State(st): State<MarketdataFeedsState>) -> axum::response::Response {
    let mut slot = st.cache.lock().await;
    if let Some((at, doc)) = slot.as_ref() {
        if at.elapsed() < CACHE_TTL {
            return Json((**doc).clone()).into_response();
        }
    }
    let now_ns = common::time::now_unix_ns();
    let b = bounds(now_ns, st.cfg.window, st.cfg.bar_lookback);
    match tokio::time::timeout(READ_TIMEOUT, read(&st.md, &b)).await {
        Ok(Ok(rows)) => {
            let doc = Arc::new(FeedStatusDoc {
                as_of_ns: now_ns,
                window_secs: st.cfg.window.as_secs(),
                bar_lookback_secs: st.cfg.bar_lookback.as_secs(),
                rows,
            });
            *slot = Some((Instant::now(), doc.clone()));
            Json((*doc).clone()).into_response()
        }
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "marketdata feed status read failed");
            unavailable()
        }
        Err(_) => {
            tracing::warn!("marketdata feed status read timed out");
            unavailable()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    #[test]
    fn source_names_fall_back_to_the_ordinal() {
        assert_eq!(source_name(9), "ALPACA_IEX");
        assert_eq!(source_name(4), "COINBASE");
        assert_eq!(source_name(99), "99");
    }

    #[test]
    fn rows_merge_bars_onto_trades_only_and_sort() {
        let rows = merge_rows(
            vec![(9, "AAPL.US".into(), 5, Some(10), Some(11))],
            vec![(4, "BTC-USD.X".into(), 7, Some(20), Some(21))],
            vec![
                ("AAPL.US".into(), 9, Some(100)),
                // A bar with no trade in the window: a zero-count trades row.
                ("BTC-USD.X".into(), 2, Some(200)),
            ],
            vec![("BTC-USD.X".into(), 3, Some(30))],
        );
        let keys: Vec<_> = rows
            .iter()
            .map(|r| (r.stream, r.source.clone(), r.instrument_id.as_str()))
            .collect();
        assert_eq!(
            keys,
            vec![
                ("crypto_mid", None, "BTC-USD.X"),
                ("quotes", Some("COINBASE".into()), "BTC-USD.X"),
                ("trades", Some("ALPACA_CRYPTO".into()), "BTC-USD.X"),
                ("trades", Some("ALPACA_IEX".into()), "AAPL.US"),
            ]
        );
        assert_eq!(rows[1].last_bar_open_ns, None, "never on quotes");
        assert_eq!(
            (rows[2].count_in_window, rows[2].last_bar_open_ns),
            (0, Some(200))
        );
        assert_eq!(rows[3].last_bar_open_ns, Some(100));
    }

    #[test]
    fn bounds_come_from_one_clock_reading() {
        let now = 1_791_301_267_000_000_000_i64;
        let b = bounds(now, Duration::from_secs(900), Duration::from_secs(345_600));
        assert_eq!(b.recv_lo_ns, now - 900_000_000_000);
        assert_eq!(
            b.ev_lo.timestamp_nanos_opt().unwrap(),
            now - 900_000_000_000 - 1_200_000_000_000
        );
        assert_eq!(
            b.bar_lo.timestamp_nanos_opt().unwrap(),
            now - 345_600_000_000_000
        );
        assert!(!Q_TRADES.contains("now()") && !Q_BARS.contains("now()"));
    }

    #[test]
    fn an_empty_doc_still_has_an_array() {
        let doc = FeedStatusDoc {
            as_of_ns: 1,
            window_secs: 900,
            bar_lookback_secs: 345_600,
            rows: vec![],
        };
        assert_eq!(
            serde_json::to_value(doc).unwrap()["rows"],
            serde_json::json!([])
        );
    }

    #[tokio::test]
    async fn an_unreachable_store_is_a_quick_503_and_is_not_cached() {
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_millis(200))
            .connect_lazy("postgres://u:p@127.0.0.1:9/none")
            .unwrap();
        let st = MarketdataFeedsState::new(
            pool,
            MarketdataFeedsConfig {
                window: Duration::from_secs(900),
                bar_lookback: Duration::from_secs(60),
            },
        );
        let started = Instant::now();
        for _ in 0..2 {
            let resp = router(st.clone())
                .oneshot(
                    Request::get("/marketdata/feeds")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            assert_eq!(&bytes[..], br#"{"error":"marketdata unavailable"}"#);
        }
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "{:?}",
            started.elapsed()
        );
        assert!(st.cache.lock().await.is_none(), "errors are never cached");
    }
}
