//! Postgres access for trade ideas. Every status change goes through
//! `state::next` under a row lock (`SELECT ... FOR UPDATE`), except the two
//! bulk claims and the sweep, whose single-statement SQL encodes the same
//! transitions and is pinned against `state::next` by the integration tests.
use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::Serialize;
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Postgres, Row, Transaction};

use contracts::admin_settings::{idea_daily_scan, IDEA_DAILY_SCAN};

use super::gate::ContextFacts;
use super::state::{self, Event, IdeaStatus};

/// The statuses the partial unique index counts as open, as a SQL list.
const OPEN_SQL: &str = "('pending','gathering','ready','analyzing','analyzed','loaded')";

/// Claim order for both claims: the operator's requests first (ad hoc ones,
/// and scan ideas the operator asked for with Analyze), then oldest first.
const CLAIM_ORDER: &str = "(origin = 'adhoc' OR requested_by IS NOT NULL) DESC, created_at";

/// The daily-scan pause (DECISIONS 26) as a claim condition, inside the
/// claim's own statement: an operator's request is claimable whatever the
/// setting, any other scan idea only while `admin_settings` does not hold
/// the pause. `$key` and `$paused` are the placeholders the caller binds to
/// [`IDEA_DAILY_SCAN`] and [`idea_daily_scan::PAUSED`].
fn unless_paused(key: u8, paused: u8) -> String {
    format!(
        "(origin = 'adhoc' OR requested_by IS NOT NULL
           OR NOT EXISTS (SELECT 1 FROM admin_settings WHERE key = ${key} AND value = ${paused}))"
    )
}

const COLS: &str = "id, symbol, origin, scan_date, direction_hint, rank_score, rank_facts, \
    status, status_reason, attempts, direction, rating, entry_px, stop_px, target_px, \
    reference_px, idea, gate, expires_at, requested_by, created_at, updated_at, loaded_at, \
    submitted_at, decided_at";

#[derive(Debug, thiserror::Error)]
pub enum IdeaDbError {
    #[error(transparent)]
    Sql(#[from] sqlx::Error),
    #[error("idea not found")]
    NotFound,
    #[error("{0}")]
    Invalid(state::Invalid),
    #[error("run {0} does not belong to this idea")]
    UnknownRun(i64),
}

#[derive(Debug, Clone, Serialize)]
pub struct IdeaRow {
    pub id: String,
    pub symbol: String,
    pub origin: String,
    pub scan_date: Option<NaiveDate>,
    pub direction_hint: Option<String>,
    pub rank_score: Option<Decimal>,
    pub rank_facts: Option<serde_json::Value>,
    pub status: IdeaStatus,
    pub status_reason: Option<String>,
    pub attempts: i16,
    pub direction: Option<String>,
    pub rating: Option<String>,
    pub entry_px: Option<Decimal>,
    pub stop_px: Option<Decimal>,
    pub target_px: Option<Decimal>,
    pub reference_px: Option<Decimal>,
    pub idea: Option<serde_json::Value>,
    pub gate: Option<serde_json::Value>,
    pub expires_at: DateTime<Utc>,
    pub requested_by: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub loaded_at: Option<DateTime<Utc>>,
    pub submitted_at: Option<DateTime<Utc>>,
    pub decided_at: Option<DateTime<Utc>>,
}

fn idea_from(r: &PgRow) -> Result<IdeaRow, sqlx::Error> {
    let status: String = r.try_get("status")?;
    let status = IdeaStatus::parse(&status).ok_or_else(|| {
        sqlx::Error::Decode(format!("unknown trade_ideas.status {status:?}").into())
    })?;
    Ok(IdeaRow {
        id: r.try_get("id")?,
        symbol: r.try_get("symbol")?,
        origin: r.try_get("origin")?,
        scan_date: r.try_get("scan_date")?,
        direction_hint: r.try_get("direction_hint")?,
        rank_score: r.try_get("rank_score")?,
        rank_facts: r.try_get("rank_facts")?,
        status,
        status_reason: r.try_get("status_reason")?,
        attempts: r.try_get("attempts")?,
        direction: r.try_get("direction")?,
        rating: r.try_get("rating")?,
        entry_px: r.try_get("entry_px")?,
        stop_px: r.try_get("stop_px")?,
        target_px: r.try_get("target_px")?,
        reference_px: r.try_get("reference_px")?,
        idea: r.try_get("idea")?,
        gate: r.try_get("gate")?,
        expires_at: r.try_get("expires_at")?,
        requested_by: r.try_get("requested_by")?,
        created_at: r.try_get("created_at")?,
        updated_at: r.try_get("updated_at")?,
        loaded_at: r.try_get("loaded_at")?,
        submitted_at: r.try_get("submitted_at")?,
        decided_at: r.try_get("decided_at")?,
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct ContextRow {
    pub context_id: i64,
    pub idea_id: String,
    pub gathered_at: DateTime<Utc>,
    pub as_of_session: NaiveDate,
    pub reference_px: Option<Decimal>,
    pub shortable: Option<bool>,
    pub atr14: Option<Decimal>,
    pub earnings_in_days: Option<i32>,
    pub earnings_reported_days_ago: Option<i32>,
    pub payload: serde_json::Value,
    pub source_status: serde_json::Value,
}

impl ContextRow {
    pub fn facts(&self) -> ContextFacts {
        ContextFacts {
            reference_px: self.reference_px,
            shortable: self.shortable,
            atr14: self.atr14,
            earnings_in_days: self.earnings_in_days,
            earnings_reported_days_ago: self.earnings_reported_days_ago,
            earnings_clear_days: super::gate::earnings_clear_days(&self.payload),
        }
    }
}

const CTX_COLS: &str = "context_id, idea_id, gathered_at, as_of_session, reference_px, shortable, \
    atr14, earnings_in_days, earnings_reported_days_ago, payload, source_status";

fn context_from(r: &PgRow) -> Result<ContextRow, sqlx::Error> {
    Ok(ContextRow {
        context_id: r.try_get("context_id")?,
        idea_id: r.try_get("idea_id")?,
        gathered_at: r.try_get("gathered_at")?,
        as_of_session: r.try_get("as_of_session")?,
        reference_px: r.try_get("reference_px")?,
        shortable: r.try_get("shortable")?,
        atr14: r.try_get("atr14")?,
        earnings_in_days: r.try_get("earnings_in_days")?,
        earnings_reported_days_ago: r.try_get("earnings_reported_days_ago")?,
        payload: r.try_get("payload")?,
        source_status: r.try_get("source_status")?,
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct RunSummary {
    pub run_id: i64,
    pub context_id: Option<i64>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub outcome: Option<String>,
    pub cost_usd: Decimal,
    pub tokens_in: Option<i64>,
    pub tokens_out: Option<i64>,
    pub models: Option<serde_json::Value>,
    pub transcript: Option<serde_json::Value>,
    pub runner_gate: Option<serde_json::Value>,
    pub error: Option<String>,
}

/// What a worker reports about one run, whatever its outcome.
#[derive(Debug, Clone, Default)]
pub struct RunReport {
    pub cost_usd: Decimal,
    pub tokens_in: Option<i64>,
    pub tokens_out: Option<i64>,
    pub models: Option<serde_json::Value>,
    pub transcript: Option<serde_json::Value>,
    pub runner_gate: Option<serde_json::Value>,
    pub error: Option<String>,
    pub fingerprint: Option<contracts::run_fingerprint::RunFingerprint>,
}

pub fn new_id() -> String {
    format!("idea_{}", uuid::Uuid::new_v4().simple())
}

/// `idea_` + 32 lowercase hex. Anything else is not an id we minted.
pub fn is_idea_id(s: &str) -> bool {
    s.strip_prefix("idea_").is_some_and(|h| {
        h.len() == 32
            && h.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

async fn lock(tx: &mut Transaction<'_, Postgres>, id: &str) -> Result<IdeaRow, IdeaDbError> {
    let row = sqlx::query(&format!(
        "SELECT {COLS} FROM trade_ideas WHERE id = $1 FOR UPDATE"
    ))
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(IdeaDbError::NotFound)?;
    Ok(idea_from(&row)?)
}

fn step(row: &IdeaRow, event: Event, max_attempts: i16) -> Result<IdeaStatus, IdeaDbError> {
    state::next(row.status, event, max_attempts).map_err(IdeaDbError::Invalid)
}

/// An open idea's id for `symbol`, if there is one.
pub async fn open_idea_for(pool: &PgPool, symbol: &str) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(&format!(
        "SELECT id FROM trade_ideas WHERE symbol = $1 AND status IN {OPEN_SQL} LIMIT 1"
    ))
    .bind(symbol)
    .fetch_optional(pool)
    .await
}

/// Queue an operator request. Returns `(id, created)`; `created` is false
/// when an open idea for the symbol already existed and is returned instead.
pub async fn insert_adhoc(
    pool: &PgPool,
    symbol: &str,
    requested_by: &str,
    expires_at: DateTime<Utc>,
) -> Result<(String, bool), sqlx::Error> {
    let id = new_id();
    let inserted: Option<String> = sqlx::query_scalar(&format!(
        "INSERT INTO trade_ideas (id, symbol, origin, expires_at, requested_by)
         VALUES ($1, $2, 'adhoc', $3, $4)
         ON CONFLICT (symbol) WHERE status IN {OPEN_SQL} DO NOTHING
         RETURNING id"
    ))
    .bind(&id)
    .bind(symbol)
    .bind(expires_at)
    .bind(requested_by)
    .fetch_optional(pool)
    .await?;
    match inserted {
        Some(id) => Ok((id, true)),
        None => match open_idea_for(pool, symbol).await? {
            Some(existing) => Ok((existing, false)),
            // Closed between the conflict and the read; one retry is enough.
            None => Box::pin(insert_adhoc(pool, symbol, requested_by, expires_at)).await,
        },
    }
}

/// Analyze on a symbol whose open idea is a scan idea not yet analysed
/// (pending, gathering, ready, or analyzing, whose run can lapse back to
/// ready): mark it as `by`'s request, so the daily-scan pause no longer holds
/// it and it is claimed like an ad hoc one. True when it marked; false for
/// any other idea, or one already requested. It stays a scan idea, so the ad
/// hoc daily cap does not count it.
pub async fn request_scan_idea(pool: &PgPool, id: &str, by: &str) -> Result<bool, sqlx::Error> {
    let marked = sqlx::query(
        "UPDATE trade_ideas SET requested_by = $2, updated_at = now()
         WHERE id = $1 AND origin = 'scan' AND requested_by IS NULL
           AND status IN ('pending', 'gathering', 'ready', 'analyzing')",
    )
    .bind(id)
    .bind(by)
    .execute(pool)
    .await?
    .rows_affected();
    Ok(marked > 0)
}

pub async fn count_adhoc_since(pool: &PgPool, since: DateTime<Utc>) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM trade_ideas WHERE origin = 'adhoc' AND created_at >= $1",
    )
    .bind(since)
    .fetch_one(pool)
    .await
}

/// Dismissed, rejected or submitted since `since`: a scan leaves it alone.
pub async fn recently_closed(
    pool: &PgPool,
    symbol: &str,
    since: DateTime<Utc>,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM trade_ideas WHERE symbol = $1
           AND status IN ('dismissed','rejected','submitted') AND updated_at >= $2)",
    )
    .bind(symbol)
    .bind(since)
    .fetch_one(pool)
    .await
}

pub struct NewCandidate<'a> {
    pub symbol: &'a str,
    pub scan_date: NaiveDate,
    pub direction_hint: Option<&'a str>,
    pub rank_score: Option<Decimal>,
    pub rank_facts: Option<&'a serde_json::Value>,
    pub expires_at: DateTime<Utc>,
}

/// `None` when an open idea for the symbol already exists.
pub async fn insert_candidate(
    pool: &PgPool,
    c: &NewCandidate<'_>,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(&format!(
        "INSERT INTO trade_ideas
           (id, symbol, origin, scan_date, direction_hint, rank_score, rank_facts, expires_at)
         VALUES ($1, $2, 'scan', $3, $4, $5, $6, $7)
         ON CONFLICT (symbol) WHERE status IN {OPEN_SQL} DO NOTHING
         RETURNING id"
    ))
    .bind(new_id())
    .bind(c.symbol)
    .bind(c.scan_date)
    .bind(c.direction_hint)
    .bind(c.rank_score)
    .bind(c.rank_facts)
    .bind(c.expires_at)
    .fetch_optional(pool)
    .await
}

pub async fn record_scan(
    pool: &PgPool,
    session_date: NaiveDate,
    universe: Option<i32>,
    ranked: Option<i32>,
    inserted: i32,
    dropped: &serde_json::Value,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO idea_scans (session_date, finished_at, universe, ranked, inserted, dropped)
         VALUES ($1, now(), $2, $3, $4, $5)
         ON CONFLICT (session_date) DO UPDATE SET finished_at = now(),
           universe = EXCLUDED.universe, ranked = EXCLUDED.ranked,
           inserted = idea_scans.inserted + EXCLUDED.inserted, dropped = EXCLUDED.dropped",
    )
    .bind(session_date)
    .bind(universe)
    .bind(ranked)
    .bind(inserted)
    .bind(dropped)
    .execute(pool)
    .await?;
    Ok(())
}

/// The most recent post-close scan, with how its ideas stand now.
#[derive(Debug, Clone, Serialize)]
pub struct ScanSummary {
    pub session_date: NaiveDate,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub universe: Option<i32>,
    pub ranked: Option<i32>,
    pub inserted: i32,
    pub dropped: serde_json::Value,
    /// Stored status -> count, for the scan ideas of that session.
    pub ideas: std::collections::BTreeMap<String, i64>,
}

pub async fn latest_scan(pool: &PgPool) -> Result<Option<ScanSummary>, sqlx::Error> {
    let Some(r) = sqlx::query(
        "SELECT session_date, started_at, finished_at, universe, ranked, inserted, dropped
         FROM idea_scans ORDER BY session_date DESC LIMIT 1",
    )
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };
    let session_date: NaiveDate = r.try_get("session_date")?;
    let counts = sqlx::query(
        "SELECT status, count(*) AS n FROM trade_ideas
         WHERE origin = 'scan' AND scan_date = $1 GROUP BY status",
    )
    .bind(session_date)
    .fetch_all(pool)
    .await?;
    let mut ideas = std::collections::BTreeMap::new();
    for c in &counts {
        ideas.insert(c.try_get::<String, _>("status")?, c.try_get::<i64, _>("n")?);
    }
    Ok(Some(ScanSummary {
        session_date,
        started_at: r.try_get("started_at")?,
        finished_at: r.try_get("finished_at")?,
        universe: r.try_get("universe")?,
        ranked: r.try_get("ranked")?,
        inserted: r.try_get("inserted")?,
        dropped: r.try_get("dropped")?,
        ideas,
    }))
}

/// pending -> gathering for up to `limit` ideas, oldest first, operator
/// requests before scan candidates. While the daily scan is paused, only
/// operator requests: no vendor calls for context nobody will grade.
pub async fn claim_context(
    pool: &PgPool,
    limit: i64,
    lease_secs: i64,
) -> Result<Vec<IdeaRow>, sqlx::Error> {
    let rows = sqlx::query(&format!(
        "UPDATE trade_ideas SET status = 'gathering',
           lease_until = now() + make_interval(secs => $2::double precision), updated_at = now()
         WHERE id IN (
           SELECT id FROM trade_ideas WHERE status = 'pending' AND expires_at > now()
             AND {held}
           ORDER BY {CLAIM_ORDER} LIMIT $1 FOR UPDATE SKIP LOCKED)
         RETURNING {COLS}",
        held = unless_paused(3, 4)
    ))
    .bind(limit)
    .bind(lease_secs as f64)
    .bind(IDEA_DAILY_SCAN)
    .bind(idea_daily_scan::PAUSED)
    .fetch_all(pool)
    .await?;
    rows.iter().map(idea_from).collect()
}

pub struct NewContext<'a> {
    pub as_of_session: NaiveDate,
    pub facts: &'a ContextFacts,
    pub payload: &'a serde_json::Value,
    pub source_status: &'a serde_json::Value,
    pub payload_sha256: &'a str,
}

/// Store a snapshot and move gathering -> ready.
pub async fn store_context(
    pool: &PgPool,
    id: &str,
    c: &NewContext<'_>,
    max_attempts: i16,
) -> Result<i64, IdeaDbError> {
    let mut tx = pool.begin().await?;
    let row = lock(&mut tx, id).await?;
    let to = step(&row, Event::ContextStored, max_attempts)?;
    let context_id: i64 = sqlx::query_scalar(
        "INSERT INTO trade_idea_contexts (idea_id, as_of_session, reference_px, shortable, atr14,
           earnings_in_days, earnings_reported_days_ago, payload, source_status, payload_sha256)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) RETURNING context_id",
    )
    .bind(id)
    .bind(c.as_of_session)
    .bind(c.facts.reference_px)
    .bind(c.facts.shortable)
    .bind(c.facts.atr14)
    .bind(c.facts.earnings_in_days)
    .bind(c.facts.earnings_reported_days_ago)
    .bind(c.payload)
    .bind(c.source_status)
    .bind(c.payload_sha256)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE trade_ideas SET status = $2, lease_until = NULL, reference_px = $3,
           updated_at = now() WHERE id = $1",
    )
    .bind(id)
    .bind(to.as_str())
    .bind(c.facts.reference_px)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(context_id)
}

pub async fn upsert_macro(
    pool: &PgPool,
    session_date: NaiveDate,
    payload: &serde_json::Value,
    source_status: &serde_json::Value,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO macro_snapshots (session_date, payload, source_status) VALUES ($1, $2, $3)
         ON CONFLICT (session_date) DO UPDATE SET payload = EXCLUDED.payload,
           source_status = EXCLUDED.source_status, gathered_at = now()",
    )
    .bind(session_date)
    .bind(payload)
    .bind(source_status)
    .execute(pool)
    .await?;
    Ok(())
}

/// One committee run in the cross-idea log (`GET /ideas/runs`, UI gap #76).
/// Never the transcript, the runner's gate or the raw error text: those stay
/// on `GET /ideas/{id}`, and the error leaves here only as a class.
#[derive(Debug, Clone)]
pub struct RunLogRow {
    pub run_id: i64,
    pub idea_id: String,
    pub symbol: String,
    pub origin: String,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub outcome: Option<String>,
    pub cost_usd: Decimal,
    pub tokens_in: Option<i64>,
    pub tokens_out: Option<i64>,
    pub models: Option<serde_json::Value>,
    pub error: Option<String>,
}

/// Runs started at or after `since`, newest first, at most `limit` (and
/// whether more exist). Uses `idea_runs_started_idx`.
pub async fn runs_window(
    pool: &PgPool,
    since: DateTime<Utc>,
    limit: i64,
) -> Result<(Vec<RunLogRow>, bool), sqlx::Error> {
    let rows = sqlx::query(
        "SELECT r.run_id, r.idea_id, t.symbol, t.origin, r.started_at, r.finished_at,
                r.outcome, r.cost_usd, r.tokens_in, r.tokens_out, r.models, r.error
           FROM idea_runs r JOIN trade_ideas t ON t.id = r.idea_id
          WHERE r.started_at >= $1
          ORDER BY r.started_at DESC, r.run_id DESC
          LIMIT $2",
    )
    .bind(since)
    .bind(limit + 1)
    .fetch_all(pool)
    .await?;
    let has_more = rows.len() as i64 > limit;
    let out = rows
        .iter()
        .take(limit as usize)
        .map(|r| {
            Ok(RunLogRow {
                run_id: r.try_get("run_id")?,
                idea_id: r.try_get("idea_id")?,
                symbol: r.try_get("symbol")?,
                origin: r.try_get("origin")?,
                started_at: r.try_get("started_at")?,
                finished_at: r.try_get("finished_at")?,
                outcome: r.try_get("outcome")?,
                cost_usd: r.try_get("cost_usd")?,
                tokens_in: r.try_get("tokens_in")?,
                tokens_out: r.try_get("tokens_out")?,
                models: r.try_get("models")?,
                error: r.try_get("error")?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?;
    Ok((out, has_more))
}

/// Per stored outcome (`None` = still open) over the same window: runs, cost
/// and tokens. The totals cover the window, not one page of it.
pub async fn runs_by_outcome(
    pool: &PgPool,
    since: DateTime<Utc>,
) -> Result<Vec<(Option<String>, i64, Decimal, i64, i64)>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT outcome, count(*) AS runs, COALESCE(SUM(cost_usd), 0) AS cost,
                COALESCE(SUM(tokens_in), 0)::BIGINT AS tin,
                COALESCE(SUM(tokens_out), 0)::BIGINT AS tout
           FROM idea_runs WHERE started_at >= $1 GROUP BY outcome",
    )
    .bind(since)
    .fetch_all(pool)
    .await?;
    rows.iter()
        .map(|r| {
            Ok((
                r.try_get("outcome")?,
                r.try_get("runs")?,
                r.try_get("cost")?,
                r.try_get("tin")?,
                r.try_get("tout")?,
            ))
        })
        .collect()
}

/// Runs and spend per New York date of `started_at`, newest first: the same
/// day boundary and the same column `spend_since` charges the daily cap on.
pub async fn runs_by_et_day(
    pool: &PgPool,
    since: DateTime<Utc>,
) -> Result<Vec<(chrono::NaiveDate, i64, Decimal)>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT (started_at AT TIME ZONE 'America/New_York')::date AS day,
                count(*) AS runs, COALESCE(SUM(cost_usd), 0) AS cost
           FROM idea_runs WHERE started_at >= $1
          GROUP BY day ORDER BY day DESC",
    )
    .bind(since)
    .fetch_all(pool)
    .await?;
    rows.iter()
        .map(|r| Ok((r.try_get("day")?, r.try_get("runs")?, r.try_get("cost")?)))
        .collect()
}

/// LLM spend recorded on runs started since `since`.
pub async fn spend_since(pool: &PgPool, since: DateTime<Utc>) -> Result<Decimal, sqlx::Error> {
    sqlx::query_scalar("SELECT COALESCE(SUM(cost_usd), 0) FROM idea_runs WHERE started_at >= $1")
        .bind(since)
        .fetch_one(pool)
        .await
}

#[derive(Debug, Clone, Serialize)]
pub struct Claimed {
    pub run_id: i64,
    pub idea: IdeaRow,
    pub context: ContextRow,
    #[serde(rename = "macro")]
    pub macro_snapshot: Option<serde_json::Value>,
}

/// ready -> analyzing for one idea (operator requests first), opening a run
/// row. `None` when nothing is ready, or nothing but scan ideas the daily
/// scan's pause holds.
pub async fn claim_analysis(
    pool: &PgPool,
    lease_secs: i64,
    max_attempts: i16,
) -> Result<Option<Claimed>, IdeaDbError> {
    let mut tx = pool.begin().await?;
    let id: Option<String> = sqlx::query_scalar(&format!(
        "SELECT id FROM trade_ideas WHERE status = 'ready' AND expires_at > now()
           AND {held}
         ORDER BY {CLAIM_ORDER} LIMIT 1 FOR UPDATE SKIP LOCKED",
        held = unless_paused(1, 2)
    ))
    .bind(IDEA_DAILY_SCAN)
    .bind(idea_daily_scan::PAUSED)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(id) = id else {
        return Ok(None);
    };
    let row = lock(&mut tx, &id).await?;
    let to = step(&row, Event::Claim, max_attempts)?;
    let ctx = sqlx::query(&format!(
        "SELECT {CTX_COLS} FROM trade_idea_contexts WHERE idea_id = $1
         ORDER BY context_id DESC LIMIT 1"
    ))
    .bind(&id)
    .fetch_optional(&mut *tx)
    .await?;
    // A ready idea with no context breaks an invariant `store_context` keeps.
    // Send it back to gather rather than analyze blind.
    let Some(ctx) = ctx else {
        sqlx::query(
            "UPDATE trade_ideas SET status = 'pending', status_reason = 'ready without context',
               updated_at = now() WHERE id = $1",
        )
        .bind(&id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Ok(None);
    };
    let context = context_from(&ctx)?;
    let row = sqlx::query(&format!(
        "UPDATE trade_ideas SET status = $2,
           lease_until = now() + make_interval(secs => $3::double precision), updated_at = now()
         WHERE id = $1 RETURNING {COLS}"
    ))
    .bind(&id)
    .bind(to.as_str())
    .bind(lease_secs as f64)
    .fetch_one(&mut *tx)
    .await?;
    let idea = idea_from(&row)?;
    let run_id: i64 = sqlx::query_scalar(
        "INSERT INTO idea_runs (idea_id, context_id) VALUES ($1, $2) RETURNING run_id",
    )
    .bind(&id)
    .bind(context.context_id)
    .fetch_one(&mut *tx)
    .await?;
    let macro_snapshot: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT payload FROM macro_snapshots WHERE session_date = $1")
            .bind(context.as_of_session)
            .fetch_optional(&mut *tx)
            .await?;
    tx.commit().await?;
    Ok(Some(Claimed {
        run_id,
        idea,
        context,
        macro_snapshot,
    }))
}

/// The context a run was given.
pub async fn run_context(
    pool: &PgPool,
    idea_id: &str,
    run_id: i64,
) -> Result<ContextRow, IdeaDbError> {
    let row = sqlx::query(&format!(
        "SELECT {} FROM idea_runs r JOIN trade_idea_contexts c ON c.context_id = r.context_id
         WHERE r.run_id = $1 AND r.idea_id = $2",
        CTX_COLS
            .split(", ")
            .map(|c| format!("c.{c}"))
            .collect::<Vec<_>>()
            .join(", ")
    ))
    .bind(run_id)
    .bind(idea_id)
    .fetch_optional(pool)
    .await?
    .ok_or(IdeaDbError::UnknownRun(run_id))?;
    Ok(context_from(&row)?)
}

/// Record what a run cost, whatever happened to the idea. Spend counts
/// toward the daily cap even if the idea was dismissed or its lease lapsed
/// meanwhile, so this runs on its own, before any status check.
pub async fn finish_run(
    pool: &PgPool,
    idea_id: &str,
    run_id: i64,
    outcome: &str,
    report: &RunReport,
) -> Result<(), IdeaDbError> {
    let updated = sqlx::query(
        "UPDATE idea_runs SET
           outcome = CASE WHEN finished_at IS NULL THEN $3 ELSE outcome END,
           finished_at = COALESCE(finished_at, now()),
           cost_usd = cost_usd + $4, tokens_in = $5, tokens_out = $6, models = $7,
           transcript = $8, runner_gate = $9, error = $10, fingerprint = $11
         WHERE run_id = $1 AND idea_id = $2",
    )
    .bind(run_id)
    .bind(idea_id)
    .bind(outcome)
    .bind(report.cost_usd)
    .bind(report.tokens_in)
    .bind(report.tokens_out)
    .bind(&report.models)
    .bind(&report.transcript)
    .bind(&report.runner_gate)
    .bind(&report.error)
    .bind(report.fingerprint.as_ref().map(sqlx::types::Json))
    .execute(pool)
    .await?;
    if updated.rows_affected() == 0 {
        return Err(IdeaDbError::UnknownRun(run_id));
    }
    Ok(())
}

pub struct AnalyzedFields<'a> {
    pub direction: &'a str,
    pub rating: &'a str,
    pub entry_px: Option<Decimal>,
    pub stop_px: Option<Decimal>,
    pub target_px: Option<Decimal>,
    pub idea: &'a serde_json::Value,
    pub gate: &'a serde_json::Value,
    pub expires_at: DateTime<Utc>,
}

/// analyzing -> analyzed.
pub async fn mark_analyzed(
    pool: &PgPool,
    id: &str,
    f: &AnalyzedFields<'_>,
    max_attempts: i16,
) -> Result<IdeaRow, IdeaDbError> {
    let mut tx = pool.begin().await?;
    let row = lock(&mut tx, id).await?;
    let to = step(&row, Event::Analyzed, max_attempts)?;
    let out = sqlx::query(&format!(
        "UPDATE trade_ideas SET status = $2, status_reason = NULL, lease_until = NULL,
           direction = $3, rating = $4, entry_px = $5, stop_px = $6, target_px = $7,
           idea = $8, gate = $9, expires_at = $10, decided_at = now(), updated_at = now()
         WHERE id = $1 RETURNING {COLS}"
    ))
    .bind(id)
    .bind(to.as_str())
    .bind(f.direction)
    .bind(f.rating)
    .bind(f.entry_px)
    .bind(f.stop_px)
    .bind(f.target_px)
    .bind(f.idea)
    .bind(f.gate)
    .bind(f.expires_at)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(idea_from(&out)?)
}

/// analyzing -> rejected (gate fail, HOLD, malformed, or the committee said
/// no). Whatever was produced is kept for the operator to read.
pub async fn mark_rejected(
    pool: &PgPool,
    id: &str,
    reason: &str,
    idea: Option<&serde_json::Value>,
    gate: Option<&serde_json::Value>,
    max_attempts: i16,
) -> Result<IdeaRow, IdeaDbError> {
    let mut tx = pool.begin().await?;
    let row = lock(&mut tx, id).await?;
    let to = step(&row, Event::Rejected, max_attempts)?;
    let out = sqlx::query(&format!(
        "UPDATE trade_ideas SET status = $2, status_reason = $3, lease_until = NULL,
           idea = $4, gate = $5, decided_at = now(), updated_at = now()
         WHERE id = $1 RETURNING {COLS}"
    ))
    .bind(id)
    .bind(to.as_str())
    .bind(reason)
    .bind(idea)
    .bind(gate)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(idea_from(&out)?)
}

/// A worker gave up on a gathering or analyzing idea.
pub async fn mark_failed_attempt(
    pool: &PgPool,
    id: &str,
    reason: &str,
    retryable: bool,
    max_attempts: i16,
) -> Result<IdeaRow, IdeaDbError> {
    let mut tx = pool.begin().await?;
    let row = lock(&mut tx, id).await?;
    let attempts_after = row.attempts.saturating_add(1);
    let to = step(
        &row,
        Event::Fail {
            attempts_after,
            retryable,
        },
        max_attempts,
    )?;
    let out = sqlx::query(&format!(
        "UPDATE trade_ideas SET status = $2, status_reason = $3, attempts = $4,
           lease_until = NULL, updated_at = now() WHERE id = $1 RETURNING {COLS}"
    ))
    .bind(id)
    .bind(to.as_str())
    .bind(reason)
    .bind(attempts_after)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(idea_from(&out)?)
}

/// Operator actions: `Load` or `Dismiss`.
/// The idea an operator's order was loaded from has been accepted by the
/// broker (PLAN B8): analyzed/loaded -> submitted. Attempts do not apply to
/// this event, so the limit passed through is irrelevant.
pub async fn mark_submitted(pool: &PgPool, id: &str) -> Result<IdeaRow, IdeaDbError> {
    operator_event(pool, id, Event::Submit, i16::MAX).await
}

pub async fn operator_event(
    pool: &PgPool,
    id: &str,
    event: Event,
    max_attempts: i16,
) -> Result<IdeaRow, IdeaDbError> {
    let mut tx = pool.begin().await?;
    let row = lock(&mut tx, id).await?;
    // An idea past its expiry is expired, whatever the sweep has done.
    if state::effective_status(row.status, row.expires_at, Utc::now()) == IdeaStatus::Expired
        && row.status != IdeaStatus::Expired
    {
        return Err(IdeaDbError::Invalid(state::Invalid {
            from: IdeaStatus::Expired,
            event,
        }));
    }
    let to = step(&row, event, max_attempts)?;
    let out = sqlx::query(&format!(
        "UPDATE trade_ideas SET status = $2, lease_until = NULL, updated_at = now(),
           loaded_at = CASE WHEN $2 = 'loaded' THEN COALESCE(loaded_at, now()) ELSE loaded_at END,
           decided_at = CASE WHEN $2 = 'dismissed' THEN now() ELSE decided_at END,
           submitted_at = CASE WHEN $2 = 'submitted' THEN COALESCE(submitted_at, now()) ELSE submitted_at END
         WHERE id = $1 RETURNING {COLS}"
    ))
    .bind(id)
    .bind(to.as_str())
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(idea_from(&out)?)
}

pub async fn get(pool: &PgPool, id: &str) -> Result<Option<IdeaRow>, sqlx::Error> {
    sqlx::query(&format!("SELECT {COLS} FROM trade_ideas WHERE id = $1"))
        .bind(id)
        .fetch_optional(pool)
        .await?
        .as_ref()
        .map(idea_from)
        .transpose()
}

/// Newest first. With a status filter, rows are matched on their EFFECTIVE
/// status: an analyzed idea past expiry is listed under `expired`, not
/// `analyzed`.
pub async fn list(
    pool: &PgPool,
    status: Option<IdeaStatus>,
    limit: i64,
) -> Result<Vec<IdeaRow>, sqlx::Error> {
    let rows = match status {
        None => {
            sqlx::query(&format!(
                "SELECT {COLS} FROM trade_ideas ORDER BY created_at DESC LIMIT $1"
            ))
            .bind(limit)
            .fetch_all(pool)
            .await?
        }
        Some(IdeaStatus::Expired) => {
            sqlx::query(&format!(
                "SELECT {COLS} FROM trade_ideas
                 WHERE status = 'expired' OR (status IN {OPEN_SQL} AND expires_at <= now())
                 ORDER BY created_at DESC LIMIT $1"
            ))
            .bind(limit)
            .fetch_all(pool)
            .await?
        }
        Some(s) => {
            let live = if s.is_open() {
                "AND expires_at > now()"
            } else {
                ""
            };
            sqlx::query(&format!(
                "SELECT {COLS} FROM trade_ideas WHERE status = $2 {live}
                 ORDER BY created_at DESC LIMIT $1"
            ))
            .bind(limit)
            .bind(s.as_str())
            .fetch_all(pool)
            .await?
        }
    };
    rows.iter().map(idea_from).collect()
}

pub async fn latest_context(pool: &PgPool, id: &str) -> Result<Option<ContextRow>, sqlx::Error> {
    sqlx::query(&format!(
        "SELECT {CTX_COLS} FROM trade_idea_contexts WHERE idea_id = $1
         ORDER BY context_id DESC LIMIT 1"
    ))
    .bind(id)
    .fetch_optional(pool)
    .await?
    .as_ref()
    .map(context_from)
    .transpose()
}

pub async fn runs(pool: &PgPool, id: &str) -> Result<Vec<RunSummary>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT run_id, context_id, started_at, finished_at, outcome, cost_usd, tokens_in,
           tokens_out, models, transcript, runner_gate, error
         FROM idea_runs WHERE idea_id = $1 ORDER BY run_id DESC",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(RunSummary {
                run_id: r.try_get("run_id")?,
                context_id: r.try_get("context_id")?,
                started_at: r.try_get("started_at")?,
                finished_at: r.try_get("finished_at")?,
                outcome: r.try_get("outcome")?,
                cost_usd: r.try_get("cost_usd")?,
                tokens_in: r.try_get("tokens_in")?,
                tokens_out: r.try_get("tokens_out")?,
                models: r.try_get("models")?,
                transcript: r.try_get("transcript")?,
                runner_gate: r.try_get("runner_gate")?,
                error: r.try_get("error")?,
            })
        })
        .collect()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct SweepCounts {
    pub expired: u64,
    pub context_lapsed: u64,
    pub analyze_lapsed: u64,
}

/// Expire open ideas past their expiry, and take back leases that ran out.
/// Each UPDATE encodes `state::next` for its event; the integration tests
/// check them against it.
pub async fn sweep(pool: &PgPool, max_attempts: i16) -> Result<SweepCounts, sqlx::Error> {
    let expired = sqlx::query(&format!(
        "UPDATE trade_ideas SET status = 'expired', lease_until = NULL, updated_at = now()
         WHERE status IN {OPEN_SQL} AND expires_at <= now()"
    ))
    .execute(pool)
    .await?
    .rows_affected();
    // `attempts` on the right-hand side is the OLD value, as in state::next's
    // `attempts_after = attempts + 1`.
    let context_lapsed = sqlx::query(
        "UPDATE trade_ideas SET attempts = attempts + 1,
           status = CASE WHEN attempts + 1 >= $1 THEN 'failed' ELSE 'pending' END,
           status_reason = 'context lease lapsed', lease_until = NULL, updated_at = now()
         WHERE status = 'gathering' AND lease_until < now()",
    )
    .bind(max_attempts)
    .execute(pool)
    .await?
    .rows_affected();
    let lapsed_ids: Vec<String> = sqlx::query_scalar(
        "UPDATE trade_ideas SET attempts = attempts + 1,
           status = CASE WHEN attempts + 1 >= $1 THEN 'failed' ELSE 'ready' END,
           status_reason = 'analysis lease lapsed', lease_until = NULL, updated_at = now()
         WHERE status = 'analyzing' AND lease_until < now() RETURNING id",
    )
    .bind(max_attempts)
    .fetch_all(pool)
    .await?;
    if !lapsed_ids.is_empty() {
        sqlx::query(
            "UPDATE idea_runs SET outcome = 'lapsed', finished_at = now()
             WHERE idea_id = ANY($1) AND finished_at IS NULL",
        )
        .bind(&lapsed_ids)
        .execute(pool)
        .await?;
    }
    Ok(SweepCounts {
        expired,
        context_lapsed,
        analyze_lapsed: lapsed_ids.len() as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idea_ids() {
        let id = new_id();
        assert!(is_idea_id(&id), "{id}");
        assert!(!is_idea_id("idea_XYZ"));
        assert!(!is_idea_id("idea_0123456789abcdef0123456789ABCDEF"));
        assert!(!is_idea_id("../etc/passwd"));
        assert!(!is_idea_id(&format!("{id}0")));
    }

    #[test]
    fn the_pause_condition_binds_its_key_and_value_and_passes_operator_requests() {
        let sql = unless_paused(3, 4);
        assert!(
            sql.starts_with("(origin = 'adhoc' OR requested_by IS NOT NULL"),
            "{sql}"
        );
        assert!(sql.contains("key = $3 AND value = $4"), "{sql}");
        assert!(CLAIM_ORDER.starts_with("(origin = 'adhoc' OR requested_by IS NOT NULL) DESC"));
    }
}
