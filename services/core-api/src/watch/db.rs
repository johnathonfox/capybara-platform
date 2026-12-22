//! `watch_events`, `watch_news` and `watch_board` (migration 0031).
//!
//! Like `levels_asks`, nothing sweeps on a timer: each claim first settles
//! what time has decided (a claimed item whose lease passed without a report
//! is failed and counted at its cap, since what it spent was never reported).

use chrono::{DateTime, TimeZone, Utc};
use contracts::run_fingerprint::RunFingerprint;
use contracts::watch::{
    self as w, clip, triage_state, NewWatchEvent, NewWatchNews, NewsTriage, TriageReport,
    WatchEvent, WatchNews,
};
use rust_decimal::Decimal;
use sqlx::{PgPool, Postgres, Row, Transaction};

/// Serialises triage and sweep claims, so the daily-cap check and the claim
/// it admits are one decision across both. The value is this table's own
/// ("wtchnews").
pub(crate) const LOCK: i64 = 0x7774_6368_6e65_7773;

#[derive(Debug, thiserror::Error)]
pub enum WatchDbError {
    #[error("not found")]
    NotFound,
    #[error("item is {0}, not claimed")]
    NotClaimed(String),
    #[error(transparent)]
    Sql(#[from] sqlx::Error),
}

pub fn ns_to_ts(ns: i64) -> DateTime<Utc> {
    Utc.timestamp_nanos(ns)
}

fn ts_to_ns(t: DateTime<Utc>) -> i64 {
    t.timestamp_nanos_opt().unwrap_or(i64::MAX)
}

/// Why a posted event is refused before it is stored.
pub fn check_event(e: &NewWatchEvent) -> Result<(), String> {
    if e.dedupe_key.trim().is_empty() || e.dedupe_key.len() > 200 {
        return Err("dedupe_key must be 1..=200 bytes".into());
    }
    if !w::kind::is_known(&e.kind) || e.kind == w::kind::NEWS {
        // News events are core-api's to make, from a triage.
        return Err(format!("kind {:?} cannot be posted", e.kind));
    }
    if !w::severity::is_known(&e.severity) {
        return Err(format!("unknown severity {:?}", e.severity));
    }
    if e.symbol.trim().is_empty() || e.symbol.len() > 16 {
        return Err("symbol must be 1..=16 bytes".into());
    }
    if e.title.trim().is_empty() {
        return Err("title is empty".into());
    }
    Ok(())
}

pub fn check_news(n: &NewWatchNews) -> Result<(), String> {
    if n.dedupe_key.trim().is_empty() || n.dedupe_key.len() > 200 {
        return Err("dedupe_key must be 1..=200 bytes".into());
    }
    if n.headline.trim().is_empty() {
        return Err("headline is empty".into());
    }
    if n.symbols.is_empty() || n.symbols.iter().any(|s| s.is_empty() || s.len() > 16) {
        return Err("symbols must be 1..=16 bytes each, at least one".into());
    }
    Ok(())
}

/// Store events; a dedupe key already stored is skipped. Returns how many
/// were new.
pub async fn insert_events(pool: &PgPool, events: &[NewWatchEvent]) -> Result<u64, sqlx::Error> {
    let mut inserted = 0;
    let mut tx = pool.begin().await?;
    for e in events {
        inserted += sqlx::query(
            "INSERT INTO watch_events \
               (dedupe_key, kind, symbol, severity, title, detail, url, observed_at, notify) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
             ON CONFLICT (dedupe_key) DO NOTHING",
        )
        .bind(&e.dedupe_key)
        .bind(&e.kind)
        .bind(&e.symbol)
        .bind(&e.severity)
        .bind(clip(&e.title, w::TITLE_MAX_CHARS))
        .bind(clip(&e.detail, w::DETAIL_MAX_CHARS))
        .bind(&e.url)
        .bind(ns_to_ts(e.observed_at_ns))
        .bind(e.notify)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    }
    tx.commit().await?;
    Ok(inserted)
}

const EVENT_COLS: &str =
    "id, kind, symbol, severity, title, detail, url, observed_at, created_at, notify, news_id";

fn event_from(r: &sqlx::postgres::PgRow) -> Result<WatchEvent, sqlx::Error> {
    Ok(WatchEvent {
        id: r.try_get("id")?,
        kind: r.try_get("kind")?,
        symbol: r.try_get("symbol")?,
        severity: r.try_get("severity")?,
        title: r.try_get("title")?,
        detail: r.try_get("detail")?,
        url: r.try_get("url")?,
        observed_at_ns: ts_to_ns(r.try_get("observed_at")?),
        created_at_ns: ts_to_ns(r.try_get("created_at")?),
        notify: r.try_get("notify")?,
        news_id: r.try_get("news_id")?,
    })
}

#[derive(Debug, Clone, Default)]
pub struct EventQuery {
    /// Only ids above this, oldest first (the telegram bot's cursor). Without
    /// it, the newest first.
    pub after_id: Option<i64>,
    pub symbol: Option<String>,
    pub notify_only: bool,
    pub limit: i64,
}

pub async fn list_events(pool: &PgPool, q: &EventQuery) -> Result<Vec<WatchEvent>, sqlx::Error> {
    let order = if q.after_id.is_some() { "ASC" } else { "DESC" };
    let rows = sqlx::query(&format!(
        "SELECT {EVENT_COLS} FROM watch_events \
          WHERE ($1::BIGINT IS NULL OR id > $1) \
            AND ($2::TEXT IS NULL OR symbol = $2 OR symbol LIKE $2 || ',%' \
                 OR symbol LIKE '%,' || $2 OR symbol LIKE '%,' || $2 || ',%') \
            AND (NOT $3 OR notify) \
          ORDER BY id {order} LIMIT $4"
    ))
    .bind(q.after_id)
    .bind(&q.symbol)
    .bind(q.notify_only)
    .bind(q.limit.clamp(1, 500))
    .fetch_all(pool)
    .await?;
    rows.iter().map(event_from).collect()
}

/// The newest event id (0 when there is none): where a fresh telegram
/// cursor starts.
pub async fn latest_event_id(pool: &PgPool) -> Result<i64, sqlx::Error> {
    let r = sqlx::query("SELECT COALESCE(MAX(id), 0) AS id FROM watch_events")
        .fetch_one(pool)
        .await?;
    r.try_get("id")
}

/// Store news; a dedupe key already stored is skipped. An item is queued
/// for triage only when triage is on and it was published inside the
/// horizon; otherwise it is `skipped`. Returns how many were new.
pub async fn insert_news(
    pool: &PgPool,
    items: &[NewWatchNews],
    triage_enabled: bool,
    horizon_secs: i64,
    now: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    let mut inserted = 0;
    let mut tx = pool.begin().await?;
    for n in items {
        let published = ns_to_ts(n.published_at_ns);
        let fresh = (now - published).num_seconds() <= horizon_secs;
        let state = if triage_enabled && fresh {
            triage_state::PENDING
        } else {
            triage_state::SKIPPED
        };
        inserted += sqlx::query(
            "INSERT INTO watch_news \
               (dedupe_key, published_at, publisher, headline, summary, url, symbols, triage_state) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
             ON CONFLICT (dedupe_key) DO NOTHING",
        )
        .bind(&n.dedupe_key)
        .bind(published)
        .bind(&n.publisher)
        .bind(&n.headline)
        .bind(&n.summary)
        .bind(&n.url)
        .bind(&n.symbols)
        .bind(state)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    }
    tx.commit().await?;
    Ok(inserted)
}

const NEWS_COLS: &str = "id, published_at, publisher, headline, summary, url, symbols, \
                         triage_state, sentiment, impact, note, triage_error";

fn news_from(r: &sqlx::postgres::PgRow) -> Result<WatchNews, sqlx::Error> {
    let sentiment: Option<String> = r.try_get("sentiment")?;
    let impact: Option<String> = r.try_get("impact")?;
    let note: Option<String> = r.try_get("note")?;
    let triage = match (sentiment, impact) {
        (Some(sentiment), Some(impact)) => Some(NewsTriage {
            sentiment,
            impact,
            note: note.unwrap_or_default(),
        }),
        _ => None,
    };
    Ok(WatchNews {
        id: r.try_get("id")?,
        published_at_ns: ts_to_ns(r.try_get("published_at")?),
        publisher: r.try_get("publisher")?,
        headline: r.try_get("headline")?,
        summary: r.try_get("summary")?,
        url: r.try_get("url")?,
        symbols: r.try_get("symbols")?,
        triage_state: r.try_get("triage_state")?,
        triage,
        triage_error: r.try_get("triage_error")?,
    })
}

pub async fn list_news(
    pool: &PgPool,
    symbol: Option<&str>,
    limit: i64,
) -> Result<Vec<WatchNews>, sqlx::Error> {
    let rows = sqlx::query(&format!(
        "SELECT {NEWS_COLS} FROM watch_news \
          WHERE ($1::TEXT IS NULL OR $1 = ANY(symbols)) \
          ORDER BY published_at DESC, id DESC LIMIT $2"
    ))
    .bind(symbol)
    .bind(limit.clamp(1, 500))
    .fetch_all(pool)
    .await?;
    rows.iter().map(news_from).collect()
}

/// A claimed item whose lease passed is failed at its cap.
async fn settle(tx: &mut Transaction<'_, Postgres>) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE watch_news SET triage_state = 'failed', cost_usd = COALESCE(run_cap_usd, 0), \
                triage_error = 'lease_lapsed', triaged_at = now() \
          WHERE triage_state = 'claimed' AND lease_until < now()",
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[derive(Debug)]
pub enum Claim {
    Nothing,
    BudgetExhausted {
        spent: Decimal,
        reserved: Decimal,
        cap: Decimal,
    },
    Work {
        item: Box<WatchNews>,
        remaining: Decimal,
    },
}

/// Claim the oldest pending item, within the day's cap: refused when the
/// day's spend, plus every claimed item's cap, plus this cap would pass it.
pub async fn claim(
    pool: &PgPool,
    run_cap: Decimal,
    daily_cap: Decimal,
    day_start: DateTime<Utc>,
    lease_secs: i64,
) -> Result<Claim, WatchDbError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(LOCK)
        .execute(&mut *tx)
        .await?;
    settle(&mut tx).await?;
    let (spent, reserved) = spend(&mut tx, day_start).await?;
    if spent + reserved + run_cap > daily_cap {
        tx.commit().await?;
        return Ok(Claim::BudgetExhausted {
            spent,
            reserved,
            cap: daily_cap,
        });
    }
    let row = sqlx::query(&format!(
        "UPDATE watch_news SET triage_state = 'claimed', claimed_at = now(), run_cap_usd = $1, \
                lease_until = now() + make_interval(secs => $2) \
          WHERE id = (SELECT id FROM watch_news WHERE triage_state = 'pending' \
                       ORDER BY published_at DESC, id DESC LIMIT 1 FOR UPDATE SKIP LOCKED) \
         RETURNING {NEWS_COLS}"
    ))
    .bind(run_cap)
    .bind(lease_secs as f64)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(match row {
        None => Claim::Nothing,
        Some(row) => Claim::Work {
            item: Box::new(news_from(&row)?),
            remaining: (daily_cap - spent - reserved - run_cap).max(Decimal::ZERO),
        },
    })
}

/// The desk's LLM spend today and what claims hold in reserve: triage and
/// the sweep and the morning brief together, under the one daily cap
/// (DECISIONS 45).
pub(crate) async fn spend(
    tx: &mut Transaction<'_, Postgres>,
    day_start: DateTime<Utc>,
) -> Result<(Decimal, Decimal), sqlx::Error> {
    let r = sqlx::query(
        "SELECT \
           (SELECT COALESCE(SUM(cost_usd) FILTER (WHERE triaged_at >= $1 \
                   AND triage_state IN ('done', 'failed')), 0) FROM watch_news) \
         + (SELECT COALESCE(SUM(cost_usd) FILTER (WHERE finished_at >= $1 \
                   AND state IN ('done', 'failed')), 0) FROM watch_sweeps) \
         + (SELECT COALESCE(SUM(cost_usd) FILTER (WHERE finished_at >= $1 \
                   AND state IN ('done', 'failed')), 0) FROM watch_morning) \
         + (SELECT COALESCE(SUM(cost_usd) FILTER (WHERE finished_at >= $1 \
                   AND state IN ('done', 'failed')), 0) FROM watch_reviews) AS spent, \
           (SELECT COALESCE(SUM(run_cap_usd) FILTER (WHERE triage_state = 'claimed'), 0) \
              FROM watch_news) \
         + (SELECT COALESCE(SUM(run_cap_usd) FILTER (WHERE state = 'claimed'), 0) \
              FROM watch_sweeps) \
         + (SELECT COALESCE(SUM(run_cap_usd) FILTER (WHERE state = 'claimed'), 0) \
              FROM watch_morning) \
         + (SELECT COALESCE(SUM(run_cap_usd) FILTER (WHERE state = 'claimed'), 0) \
              FROM watch_reviews) AS reserved",
    )
    .bind(day_start)
    .fetch_one(&mut **tx)
    .await?;
    Ok((r.try_get("spent")?, r.try_get("reserved")?))
}

/// The day's spend, what claims hold in reserve, and the queue's depth.
pub async fn budget(
    pool: &PgPool,
    day_start: DateTime<Utc>,
) -> Result<(Decimal, Decimal, i64), sqlx::Error> {
    let mut tx = pool.begin().await?;
    let (spent, reserved) = spend(&mut tx, day_start).await?;
    let r = sqlx::query("SELECT COUNT(*) AS n FROM watch_news WHERE triage_state = 'pending'")
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok((spent, reserved, r.try_get("n")?))
}

/// Record a claimed item's triage and, when core-api's rule says so, the
/// event it becomes (one transaction). Returns the item and the event, if
/// one was made.
pub async fn report(
    pool: &PgPool,
    id: i64,
    rep: &TriageReport,
) -> Result<(WatchNews, Option<WatchEvent>), WatchDbError> {
    let mut tx = pool.begin().await?;
    let state: Option<String> =
        sqlx::query_scalar("SELECT triage_state FROM watch_news WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    match state.as_deref() {
        None => return Err(WatchDbError::NotFound),
        Some(triage_state::CLAIMED) => {}
        Some(other) => return Err(WatchDbError::NotClaimed(other.to_string())),
    }
    let note = clip(&rep.triage.note, w::NOTE_MAX_CHARS);
    let row = sqlx::query(&format!(
        "UPDATE watch_news SET triage_state = 'done', cost_usd = $2, model = $3, sentiment = $4, \
                impact = $5, note = $6, fingerprint = $7, triaged_at = now(), lease_until = NULL \
          WHERE id = $1 RETURNING {NEWS_COLS}"
    ))
    .bind(id)
    .bind(rep.cost_usd.max(Decimal::ZERO))
    .bind(&rep.model)
    .bind(&rep.triage.sentiment)
    .bind(&rep.triage.impact)
    .bind(&note)
    .bind(rep.fingerprint.as_ref().map(sqlx::types::Json))
    .fetch_one(&mut *tx)
    .await?;
    let item = news_from(&row)?;
    let event = match w::news_event_rule(&rep.triage) {
        None => None,
        Some(sev) => {
            let e = news_event(&item, sev, &note);
            let r = sqlx::query(&format!(
                "INSERT INTO watch_events \
                   (dedupe_key, kind, symbol, severity, title, detail, url, observed_at, notify, \
                    news_id) \
                 VALUES ($1, 'news', $2, $3, $4, $5, $6, $7, TRUE, $8) \
                 ON CONFLICT (dedupe_key) DO NOTHING RETURNING {EVENT_COLS}"
            ))
            .bind(&e.dedupe_key)
            .bind(&e.symbol)
            .bind(&e.severity)
            .bind(&e.title)
            .bind(&e.detail)
            .bind(&e.url)
            .bind(ns_to_ts(item.published_at_ns))
            .bind(item.id)
            .fetch_optional(&mut *tx)
            .await?;
            r.as_ref().map(event_from).transpose()?
        }
    };
    tx.commit().await?;
    Ok((item, event))
}

/// The event a reported item becomes: the labels and symbols in the title,
/// the vendor's headline and the model's one line in the detail.
pub fn news_event(item: &WatchNews, severity: &str, note: &str) -> NewWatchEvent {
    let label = match item.triage.as_ref() {
        Some(t) => format!("{} {}", t.impact.to_uppercase(), t.sentiment.to_uppercase()),
        None => "NEWS".into(),
    };
    let symbols = item.symbols.join(",");
    let detail = if note.is_empty() {
        item.headline.clone()
    } else {
        format!("{}\n{}", item.headline, note)
    };
    NewWatchEvent {
        dedupe_key: format!("news:{}", item.id),
        kind: w::kind::NEWS.into(),
        symbol: clip(&symbols, 64),
        severity: severity.into(),
        title: clip(&format!("{label} NEWS: {symbols}"), w::TITLE_MAX_CHARS),
        detail: clip(&detail, w::DETAIL_MAX_CHARS),
        url: item.url.clone(),
        observed_at_ns: item.published_at_ns,
        notify: true,
    }
}

/// Fail a claimed item, with what it cost and a short kind.
pub async fn fail(
    pool: &PgPool,
    id: i64,
    cost: Decimal,
    error: &str,
    fingerprint: Option<&RunFingerprint>,
) -> Result<(), WatchDbError> {
    let r = sqlx::query(
        "UPDATE watch_news SET triage_state = 'failed', cost_usd = $2, triage_error = $3, \
                fingerprint = $4, \
                triaged_at = now(), lease_until = NULL \
          WHERE id = $1 AND triage_state = 'claimed'",
    )
    .bind(id)
    .bind(cost.max(Decimal::ZERO))
    .bind(clip(error, 80))
    .bind(fingerprint.map(sqlx::types::Json))
    .execute(pool)
    .await?;
    if r.rows_affected() == 0 {
        let state: Option<String> =
            sqlx::query_scalar("SELECT triage_state FROM watch_news WHERE id = $1")
                .bind(id)
                .fetch_optional(pool)
                .await?;
        return Err(match state {
            None => WatchDbError::NotFound,
            Some(s) => WatchDbError::NotClaimed(s),
        });
    }
    Ok(())
}

pub async fn put_board(
    pool: &PgPool,
    board: &serde_json::Value,
    heartbeat: &serde_json::Value,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO watch_board (singleton, board, heartbeat, updated_at) \
         VALUES (TRUE, $1, $2, now()) \
         ON CONFLICT (singleton) DO UPDATE SET board = $1, heartbeat = $2, updated_at = now()",
    )
    .bind(board)
    .bind(heartbeat)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn get_board(
    pool: &PgPool,
) -> Result<Option<(serde_json::Value, serde_json::Value, DateTime<Utc>)>, sqlx::Error> {
    let r = sqlx::query("SELECT board, heartbeat, updated_at FROM watch_board")
        .fetch_optional(pool)
        .await?;
    r.map(|r| {
        Ok((
            r.try_get("board")?,
            r.try_get("heartbeat")?,
            r.try_get("updated_at")?,
        ))
    })
    .transpose()
}

/// Store FINRA short-sale volume rows; a day's file read again replaces the
/// row (FINRA may update a file on a later day).
pub async fn upsert_short_volume(
    pool: &PgPool,
    rows: &[contracts::watch::ShortVolumeDay],
) -> Result<u64, sqlx::Error> {
    let mut n = 0;
    for r in rows {
        let day = chrono::NaiveDate::parse_from_str(&r.day, "%Y-%m-%d")
            .map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
        n += sqlx::query(
            "INSERT INTO watch_short_volume (day, symbol, short_volume, short_exempt_volume, total_volume) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (day, symbol) DO UPDATE SET short_volume = EXCLUDED.short_volume, \
               short_exempt_volume = EXCLUDED.short_exempt_volume, \
               total_volume = EXCLUDED.total_volume, received_at = now()",
        )
        .bind(day)
        .bind(&r.symbol)
        .bind(r.short_volume)
        .bind(r.short_exempt_volume)
        .bind(r.total_volume)
        .execute(pool)
        .await?
        .rows_affected();
    }
    Ok(n)
}

/// The trade dates held since `since`, oldest first.
pub async fn short_volume_days(
    pool: &PgPool,
    since: chrono::NaiveDate,
) -> Result<Vec<String>, sqlx::Error> {
    let days: Vec<chrono::NaiveDate> = sqlx::query_scalar(
        "SELECT DISTINCT day FROM watch_short_volume WHERE day >= $1 ORDER BY day",
    )
    .bind(since)
    .fetch_all(pool)
    .await?;
    Ok(days.into_iter().map(|d| d.to_string()).collect())
}

/// Store earnings rows; a re-read of the same report replaces it.
pub async fn upsert_earnings(
    pool: &PgPool,
    rows: &[contracts::watch::WatchEarnings],
) -> Result<u64, sqlx::Error> {
    let mut n = 0;
    for r in rows {
        let date = chrono::NaiveDate::parse_from_str(&r.date, "%Y-%m-%d")
            .map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
        n += sqlx::query(
            "INSERT INTO watch_earnings (symbol, date, time, eps_estimate, eps_actual, \
               revenue_estimate, revenue_actual, fiscal_quarter, fiscal_year) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
             ON CONFLICT (symbol, date) DO UPDATE SET time = EXCLUDED.time, \
               eps_estimate = EXCLUDED.eps_estimate, eps_actual = EXCLUDED.eps_actual, \
               revenue_estimate = EXCLUDED.revenue_estimate, \
               revenue_actual = EXCLUDED.revenue_actual, \
               fiscal_quarter = EXCLUDED.fiscal_quarter, fiscal_year = EXCLUDED.fiscal_year, \
               updated_at = now()",
        )
        .bind(&r.symbol)
        .bind(date)
        .bind(&r.time)
        .bind(r.eps_estimate)
        .bind(r.eps_actual)
        .bind(r.revenue_estimate)
        .bind(r.revenue_actual)
        .bind(r.fiscal_quarter)
        .bind(r.fiscal_year)
        .execute(pool)
        .await?
        .rows_affected();
    }
    Ok(n)
}

/// Upserts the constituents' fundamentals (W11), one row per symbol.
pub async fn upsert_fundamentals(
    pool: &PgPool,
    rows: &[contracts::watch::WatchFundamentals],
) -> Result<u64, sqlx::Error> {
    let mut n = 0;
    for r in rows {
        let as_of = chrono::NaiveDate::parse_from_str(&r.as_of, "%Y-%m-%d")
            .map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
        n += sqlx::query(
            "INSERT INTO watch_fundamentals (symbol, as_of, revenue_growth_ttm_yoy, \
               revenue_growth_quarterly_yoy, gross_margin_ttm, operating_margin_ttm, \
               net_margin_ttm, pe_ttm, ps_ttm, forward_pe, forward_peg, raw) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12) \
             ON CONFLICT (symbol) DO UPDATE SET as_of = EXCLUDED.as_of, \
               revenue_growth_ttm_yoy = EXCLUDED.revenue_growth_ttm_yoy, \
               revenue_growth_quarterly_yoy = EXCLUDED.revenue_growth_quarterly_yoy, \
               gross_margin_ttm = EXCLUDED.gross_margin_ttm, \
               operating_margin_ttm = EXCLUDED.operating_margin_ttm, \
               net_margin_ttm = EXCLUDED.net_margin_ttm, pe_ttm = EXCLUDED.pe_ttm, \
               ps_ttm = EXCLUDED.ps_ttm, forward_pe = EXCLUDED.forward_pe, \
               forward_peg = EXCLUDED.forward_peg, raw = EXCLUDED.raw, updated_at = now()",
        )
        .bind(&r.symbol)
        .bind(as_of)
        .bind(r.revenue_growth_ttm_yoy)
        .bind(r.revenue_growth_quarterly_yoy)
        .bind(r.gross_margin_ttm)
        .bind(r.operating_margin_ttm)
        .bind(r.net_margin_ttm)
        .bind(r.pe_ttm)
        .bind(r.ps_ttm)
        .bind(r.forward_pe)
        .bind(r.forward_peg)
        .bind(&r.raw)
        .execute(pool)
        .await?
        .rows_affected();
    }
    Ok(n)
}

/// Every stored fundamentals row; `raw` only when `with_raw`.
pub async fn list_fundamentals<'e, E>(
    ex: E,
    with_raw: bool,
) -> Result<Vec<contracts::watch::WatchFundamentals>, sqlx::Error>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    let rows = sqlx::query(
        "SELECT symbol, as_of, revenue_growth_ttm_yoy, revenue_growth_quarterly_yoy, \
                gross_margin_ttm, operating_margin_ttm, net_margin_ttm, pe_ttm, ps_ttm, \
                forward_pe, forward_peg, \
                CASE WHEN $1 THEN raw END AS raw \
           FROM watch_fundamentals ORDER BY symbol",
    )
    .bind(with_raw)
    .fetch_all(ex)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(contracts::watch::WatchFundamentals {
                symbol: r.try_get("symbol")?,
                as_of: r.try_get::<chrono::NaiveDate, _>("as_of")?.to_string(),
                revenue_growth_ttm_yoy: r.try_get("revenue_growth_ttm_yoy")?,
                revenue_growth_quarterly_yoy: r.try_get("revenue_growth_quarterly_yoy")?,
                gross_margin_ttm: r.try_get("gross_margin_ttm")?,
                operating_margin_ttm: r.try_get("operating_margin_ttm")?,
                net_margin_ttm: r.try_get("net_margin_ttm")?,
                pe_ttm: r.try_get("pe_ttm")?,
                ps_ttm: r.try_get("ps_ttm")?,
                forward_pe: r.try_get("forward_pe")?,
                forward_peg: r.try_get("forward_peg")?,
                raw: r.try_get("raw")?,
            })
        })
        .collect()
}

/// Upserts EPS surprises, one row per symbol and fiscal quarter.
pub async fn upsert_eps_surprises(
    pool: &PgPool,
    rows: &[contracts::watch::WatchEpsSurprise],
) -> Result<u64, sqlx::Error> {
    let mut n = 0;
    for r in rows {
        let period = chrono::NaiveDate::parse_from_str(&r.period, "%Y-%m-%d")
            .map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
        n += sqlx::query(
            "INSERT INTO watch_eps_surprises (symbol, fiscal_year, fiscal_quarter, period, \
               eps_estimate, eps_actual) VALUES ($1, $2, $3, $4, $5, $6) \
             ON CONFLICT (symbol, fiscal_year, fiscal_quarter) DO UPDATE SET \
               period = EXCLUDED.period, eps_estimate = EXCLUDED.eps_estimate, \
               eps_actual = EXCLUDED.eps_actual, updated_at = now()",
        )
        .bind(&r.symbol)
        .bind(r.fiscal_year)
        .bind(r.fiscal_quarter)
        .bind(period)
        .bind(r.eps_estimate)
        .bind(r.eps_actual)
        .execute(pool)
        .await?
        .rows_affected();
    }
    Ok(n)
}

/// One symbol's EPS surprises, newest fiscal quarter first.
pub async fn list_eps_surprises_for<'e, E>(
    ex: E,
    symbol: &str,
    limit: i64,
) -> Result<Vec<contracts::watch::WatchEpsSurprise>, sqlx::Error>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    let rows = sqlx::query(
        "SELECT symbol, fiscal_year, fiscal_quarter, period, eps_estimate, eps_actual \
           FROM watch_eps_surprises WHERE symbol = $1 \
          ORDER BY fiscal_year DESC, fiscal_quarter DESC LIMIT $2",
    )
    .bind(symbol)
    .bind(limit)
    .fetch_all(ex)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(contracts::watch::WatchEpsSurprise {
                symbol: r.try_get("symbol")?,
                fiscal_year: r.try_get("fiscal_year")?,
                fiscal_quarter: r.try_get("fiscal_quarter")?,
                period: r.try_get::<chrono::NaiveDate, _>("period")?.to_string(),
                eps_estimate: r.try_get("eps_estimate")?,
                eps_actual: r.try_get("eps_actual")?,
            })
        })
        .collect()
}

/// One symbol's stored reports, newest first (the per-stock page).
pub async fn list_earnings_for<'e, E>(
    ex: E,
    symbol: &str,
    limit: i64,
) -> Result<Vec<contracts::watch::WatchEarnings>, sqlx::Error>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    let rows = sqlx::query(
        "SELECT symbol, date, time, eps_estimate, eps_actual, revenue_estimate, revenue_actual, \
                fiscal_quarter, fiscal_year FROM watch_earnings \
          WHERE symbol = $1 ORDER BY date DESC LIMIT $2",
    )
    .bind(symbol)
    .bind(limit)
    .fetch_all(ex)
    .await?;
    rows.iter().map(earnings_from).collect()
}

fn earnings_from(
    r: &sqlx::postgres::PgRow,
) -> Result<contracts::watch::WatchEarnings, sqlx::Error> {
    Ok(contracts::watch::WatchEarnings {
        symbol: r.try_get("symbol")?,
        date: r.try_get::<chrono::NaiveDate, _>("date")?.to_string(),
        time: r.try_get("time")?,
        eps_estimate: r.try_get("eps_estimate")?,
        eps_actual: r.try_get("eps_actual")?,
        revenue_estimate: r.try_get("revenue_estimate")?,
        revenue_actual: r.try_get("revenue_actual")?,
        fiscal_quarter: r.try_get("fiscal_quarter")?,
        fiscal_year: r.try_get("fiscal_year")?,
    })
}

/// Earnings rows dated from `from` to `to`, by date.
pub async fn list_earnings<'e, E>(
    ex: E,
    from: chrono::NaiveDate,
    to: chrono::NaiveDate,
) -> Result<Vec<contracts::watch::WatchEarnings>, sqlx::Error>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    let rows = sqlx::query(
        "SELECT symbol, date, time, eps_estimate, eps_actual, revenue_estimate, revenue_actual, \
                fiscal_quarter, fiscal_year FROM watch_earnings \
          WHERE date BETWEEN $1 AND $2 ORDER BY date, symbol",
    )
    .bind(from)
    .bind(to)
    .fetch_all(ex)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(contracts::watch::WatchEarnings {
                symbol: r.try_get("symbol")?,
                date: r.try_get::<chrono::NaiveDate, _>("date")?.to_string(),
                time: r.try_get("time")?,
                eps_estimate: r.try_get("eps_estimate")?,
                eps_actual: r.try_get("eps_actual")?,
                revenue_estimate: r.try_get("revenue_estimate")?,
                revenue_actual: r.try_get("revenue_actual")?,
                fiscal_quarter: r.try_get("fiscal_quarter")?,
                fiscal_year: r.try_get("fiscal_year")?,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev() -> NewWatchEvent {
        NewWatchEvent {
            dedupe_key: "move:NVDA:down:1".into(),
            kind: "move".into(),
            symbol: "NVDA".into(),
            severity: "warn".into(),
            title: "NVDA DOWN".into(),
            detail: "x".into(),
            url: None,
            observed_at_ns: 1,
            notify: true,
        }
    }

    #[test]
    fn a_posted_news_event_or_unknown_label_is_refused() {
        assert!(check_event(&ev()).is_ok());
        assert!(check_event(&NewWatchEvent {
            kind: "news".into(),
            ..ev()
        })
        .is_err());
        assert!(check_event(&NewWatchEvent {
            severity: "loud".into(),
            ..ev()
        })
        .is_err());
        assert!(check_event(&NewWatchEvent {
            dedupe_key: " ".into(),
            ..ev()
        })
        .is_err());
    }

    #[test]
    fn a_news_event_carries_the_labels_symbols_headline_and_note() {
        let item = WatchNews {
            id: 7,
            published_at_ns: 5,
            publisher: None,
            headline: "Chipmaker cuts guidance".into(),
            summary: None,
            url: Some("https://x".into()),
            symbols: vec!["NVDA".into(), "AMD".into()],
            triage_state: "done".into(),
            triage: Some(NewsTriage {
                sentiment: "negative".into(),
                impact: "major".into(),
                note: "n".into(),
            }),
            triage_error: None,
        };
        let e = news_event(&item, "page", "Guidance cut for the quarter");
        assert_eq!(e.dedupe_key, "news:7");
        assert_eq!(e.symbol, "NVDA,AMD");
        assert_eq!(e.title, "MAJOR NEGATIVE NEWS: NVDA,AMD");
        assert_eq!(
            e.detail,
            "Chipmaker cuts guidance\nGuidance cut for the quarter"
        );
        assert_eq!(e.url.as_deref(), Some("https://x"));
    }
}
