//! Storage for strategy briefs (DECISIONS 22): `strategy_briefs` and
//! `strategy_brief_runs` (migration 0025). Every status change goes through
//! [`super::state::next`]; the verdict on a registered version is read from
//! the registry's own tables ([`registry_outcome`]), never stored here.

use chrono::{DateTime, Utc};
use contracts::brief_ops::{CheckedBrief, RegistryVerdictView};
use rust_decimal::Decimal;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, PgPool, Postgres, Row, Transaction};

use super::state::{self, BriefStatus, Event};

#[derive(Debug, thiserror::Error)]
pub enum BriefDbError {
    #[error(transparent)]
    Sql(#[from] sqlx::Error),
    #[error("brief not found")]
    NotFound,
    #[error("{0}")]
    Invalid(state::Invalid),
    #[error("run {0} is not this brief's current run")]
    NotCurrentRun(i64),
    #[error("{0}")]
    Version(&'static str),
}

pub fn new_id() -> String {
    format!("brief_{}", uuid::Uuid::new_v4().simple())
}

#[derive(Debug, Clone)]
pub struct BriefRow {
    pub id: String,
    pub instrument_id: String,
    pub objective: String,
    pub long_only: bool,
    pub long_only_reason: String,
    pub strategy_id: String,
    pub strategy_id_source: String,
    pub status: String,
    pub status_reason: Option<String>,
    pub attempts: i16,
    pub lease_until: Option<DateTime<Utc>>,
    pub current_run_id: Option<i64>,
    pub expires_at: DateTime<Utc>,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

const COLS: &str = "id, instrument_id, objective, long_only, long_only_reason, strategy_id, \
    strategy_id_source, status, status_reason, attempts, lease_until, current_run_id, \
    expires_at, created_by, created_at, finished_at";

fn brief_from(r: &PgRow) -> Result<BriefRow, sqlx::Error> {
    Ok(BriefRow {
        id: r.try_get("id")?,
        instrument_id: r.try_get("instrument_id")?,
        objective: r.try_get("objective")?,
        long_only: r.try_get("long_only")?,
        long_only_reason: r.try_get("long_only_reason")?,
        strategy_id: r.try_get("strategy_id")?,
        strategy_id_source: r.try_get("strategy_id_source")?,
        status: r.try_get("status")?,
        status_reason: r.try_get("status_reason")?,
        attempts: r.try_get("attempts")?,
        lease_until: r.try_get("lease_until")?,
        current_run_id: r.try_get("current_run_id")?,
        expires_at: r.try_get("expires_at")?,
        created_by: r.try_get("created_by")?,
        created_at: r.try_get("created_at")?,
        finished_at: r.try_get("finished_at")?,
    })
}

impl BriefRow {
    pub fn status(&self) -> BriefStatus {
        BriefStatus::parse(&self.status).unwrap_or(BriefStatus::Failed)
    }

    /// The status a reader sees: a queued brief past its expiry reads as
    /// expired even before the sweep runs.
    pub fn effective_status(&self, now: DateTime<Utc>) -> &str {
        if self.status() == BriefStatus::Queued && self.expires_at <= now {
            contracts::brief_ops::brief_status::EXPIRED
        } else {
            &self.status
        }
    }
}

#[derive(Debug, Clone)]
pub struct RunRow {
    pub run_id: i64,
    pub brief_id: String,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub outcome: Option<String>,
    pub run_cap_usd: Decimal,
    pub cost_usd: Decimal,
    pub cost_estimated: bool,
    pub tokens_in: Option<i64>,
    pub tokens_out: Option<i64>,
    pub models: Option<serde_json::Value>,
    pub transcript: Option<serde_json::Value>,
    pub strategy_id: Option<String>,
    pub strategy_version: Option<i32>,
    pub runner_verdict: Option<String>,
    pub brief_check: Option<String>,
    pub error_class: Option<String>,
}

const RUN_COLS: &str =
    "run_id, brief_id, started_at, finished_at, outcome, run_cap_usd, cost_usd, \
    cost_estimated, tokens_in, tokens_out, models, transcript, strategy_id, strategy_version, \
    runner_verdict, brief_check, error_class";

fn run_from(r: &PgRow) -> Result<RunRow, sqlx::Error> {
    Ok(RunRow {
        run_id: r.try_get("run_id")?,
        brief_id: r.try_get("brief_id")?,
        started_at: r.try_get("started_at")?,
        finished_at: r.try_get("finished_at")?,
        outcome: r.try_get("outcome")?,
        run_cap_usd: r.try_get("run_cap_usd")?,
        cost_usd: r.try_get("cost_usd")?,
        cost_estimated: r.try_get("cost_estimated")?,
        tokens_in: r.try_get("tokens_in")?,
        tokens_out: r.try_get("tokens_out")?,
        models: r.try_get("models")?,
        transcript: r.try_get("transcript")?,
        strategy_id: r.try_get("strategy_id")?,
        strategy_version: r.try_get("strategy_version")?,
        runner_verdict: r.try_get("runner_verdict")?,
        brief_check: r.try_get("brief_check")?,
        error_class: r.try_get("error_class")?,
    })
}

/// Serialises claims, so the daily-cap check and the run it admits are one
/// decision (`pg_advisory_xact_lock`, released at commit). The value is this
/// table's own ("briefs").
const CLAIM_LOCK: i64 = 0x6272_6965_6673_0001;

// ---------- create ----------

/// What already holds a lineage, if anything.
pub enum LineageHolder {
    /// An open brief for the same lineage, instrument, objective and side
    /// rule: the caller returns it instead of paying for a second run.
    OpenSame(Box<BriefRow>),
    /// A brief for the same lineage with another instrument or objective, or
    /// an open one with the other side rule.
    OtherBrief,
    /// A registered lineage whose newest spec trades another instrument.
    OtherInstrument,
    /// A derived lineage that already has versions, none of them a brief's:
    /// a scheduled or hand-registered strategy whose id the 16-bit digest
    /// landed on (BACKLOG `SB-1`). A brief must not author its next version
    /// unless the operator names it.
    NotABrief,
    Free,
}

/// `derived`: the id was derived from the instrument and objective
/// (`promotion::lineage::lineage_id`), not named by the operator.
pub async fn lineage_holder(
    conn: &mut PgConnection,
    strategy_id: &str,
    b: &CheckedBrief,
    derived: bool,
) -> Result<LineageHolder, sqlx::Error> {
    let rows = sqlx::query(&format!(
        "SELECT {COLS} FROM strategy_briefs WHERE strategy_id = $1 ORDER BY created_at DESC"
    ))
    .bind(strategy_id)
    .fetch_all(&mut *conn)
    .await?;
    let briefs = rows.iter().map(brief_from).collect::<Result<Vec<_>, _>>()?;
    let no_brief = briefs.is_empty();
    if briefs
        .iter()
        .any(|o| o.instrument_id != b.instrument_id || o.objective != b.objective)
    {
        return Ok(LineageHolder::OtherBrief);
    }
    if let Some(open) = briefs
        .into_iter()
        .find(|o| contracts::brief_ops::brief_status::OPEN.contains(&o.status.as_str()))
    {
        // The same request with the other side rule is not the same request;
        // returning the open one would drop the operator's choice silently.
        return Ok(if open.long_only == b.long_only {
            LineageHolder::OpenSame(Box::new(open))
        } else {
            LineageHolder::OtherBrief
        });
    }
    let newest_spec: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT spec FROM strategies WHERE id = $1 ORDER BY version DESC LIMIT 1",
    )
    .bind(strategy_id)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(spec) = &newest_spec {
        if spec_instrument(spec).as_deref() != Some(b.instrument_id.as_str()) {
            return Ok(LineageHolder::OtherInstrument);
        }
    }
    // SB-1: the scheduled factory derives its ids by the same scheme. A
    // derived lineage with versions and no brief behind any of them is
    // another author's, reached by a digest collision. No brief can be
    // missing here: a brief for the same instrument and objective derives
    // this id and would be in `briefs`.
    if derived && no_brief && newest_spec.is_some() {
        return Ok(LineageHolder::NotABrief);
    }
    Ok(LineageHolder::Free)
}

/// The single instrument a stored spec trades, if its universe is one static
/// symbol.
pub fn spec_instrument(spec: &serde_json::Value) -> Option<String> {
    let parsed = contracts::spec::parse_any(&spec.to_string()).ok()?;
    match parsed.universe() {
        contracts::spec::Universe::Static(u) if u.symbols.len() == 1 => Some(u.symbols[0].clone()),
        _ => None,
    }
}

pub async fn count_created_since<'e>(
    e: impl sqlx::PgExecutor<'e>,
    since: DateTime<Utc>,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT count(*) FROM strategy_briefs WHERE created_at >= $1")
        .bind(since)
        .fetch_one(e)
        .await
}

pub async fn count_open<'e>(e: impl sqlx::PgExecutor<'e>) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT count(*) FROM strategy_briefs WHERE status IN ('queued', 'authoring') \
           AND (status = 'authoring' OR expires_at > now())",
    )
    .fetch_one(e)
    .await
}

/// Serialises creates, so the open and per-day counts and the insert they
/// admit are one decision.
const CREATE_LOCK: i64 = 0x6272_6965_6673_0002;

/// The limits a create is checked against.
pub struct CreateLimits {
    pub day_start: DateTime<Utc>,
    pub daily_max: i64,
    pub max_open: i64,
    pub expires_at: DateTime<Utc>,
}

pub enum Created {
    New(String),
    /// The open brief for this exact request.
    Existing(Box<BriefRow>),
    OtherBrief,
    OtherInstrument,
    /// A derived lineage held by versions no brief registered (`SB-1`).
    NotABrief,
    DailyLimit(i64),
    TooManyOpen(i64),
    /// The brief's equity is not followed and the followed set is at its cap
    /// (DECISIONS 23): nothing was queued or followed.
    FollowCapReached(i64),
}

/// A brief on a stock outside the registry follows it in the same
/// transaction that queues it (DECISIONS 23), holding the followed set's lock
/// so an unfollow cannot land between the two.
pub struct BriefFollow<'a> {
    pub by: &'a str,
    pub cap: u32,
}

/// Queue a checked brief, in the order the design fixes: an open duplicate
/// first (no limit applies to getting the same brief back), then the lineage,
/// the per-day count, and the open count.
pub async fn create(
    pool: &PgPool,
    b: &CheckedBrief,
    strategy_id: &str,
    strategy_id_source: &str,
    created_by: &str,
    lim: &CreateLimits,
    follow: Option<BriefFollow<'_>>,
) -> Result<Created, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(CREATE_LOCK)
        .execute(&mut *tx)
        .await?;
    // Always after CREATE_LOCK, and nothing takes them the other way round:
    // follow and unfollow take only the set's lock.
    if follow.is_some() {
        crate::followed::db::lock(&mut tx).await?;
    }
    // A queued brief of this lineage past its expiry holds the open-lineage
    // index until the sweep reaches it: expire it here, as the sweep would
    // (`state::next`'s queued + expire arm), rather than hand it back as
    // the open brief.
    sqlx::query(
        "UPDATE strategy_briefs SET status = 'expired', finished_at = now(), updated_at = now() \
          WHERE strategy_id = $1 AND status = 'queued' AND expires_at <= now()",
    )
    .bind(strategy_id)
    .execute(&mut *tx)
    .await?;
    let derived = strategy_id_source == "derived";
    match lineage_holder(&mut tx, strategy_id, b, derived).await? {
        LineageHolder::OpenSame(o) => return Ok(Created::Existing(o)),
        LineageHolder::OtherBrief => return Ok(Created::OtherBrief),
        LineageHolder::OtherInstrument => return Ok(Created::OtherInstrument),
        LineageHolder::NotABrief => return Ok(Created::NotABrief),
        LineageHolder::Free => {}
    }
    let n = count_created_since(&mut *tx, lim.day_start).await?;
    if n >= lim.daily_max {
        return Ok(Created::DailyLimit(n));
    }
    let n = count_open(&mut *tx).await?;
    if n >= lim.max_open {
        return Ok(Created::TooManyOpen(n));
    }
    if let Some(f) = follow {
        let reason = contracts::followed::reason::BRIEF;
        match crate::followed::db::follow_locked(&mut tx, &b.instrument_id, f.by, reason, f.cap)
            .await?
        {
            crate::followed::db::Follow::CapReached(n) => return Ok(Created::FollowCapReached(n)),
            crate::followed::db::Follow::New | crate::followed::db::Follow::Existing => {}
        }
    }
    let id = new_id();
    sqlx::query(
        "INSERT INTO strategy_briefs (id, instrument_id, objective, long_only, long_only_reason, \
           strategy_id, strategy_id_source, expires_at, created_by) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
    )
    .bind(&id)
    .bind(&b.instrument_id)
    .bind(&b.objective)
    .bind(b.long_only)
    .bind(b.long_only_reason)
    .bind(strategy_id)
    .bind(strategy_id_source)
    .bind(lim.expires_at)
    .bind(created_by)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Created::New(id))
}

// ---------- budget and claim ----------

/// Spend recorded on runs started since `since`, and the caps of runs still
/// in flight (held against the daily cap until they report).
pub async fn spend_and_reserved(
    pool: &PgPool,
    since: DateTime<Utc>,
) -> Result<(Decimal, Decimal), sqlx::Error> {
    let r = sqlx::query(
        "SELECT COALESCE(SUM(cost_usd) FILTER (WHERE started_at >= $1), 0) AS spent, \
                COALESCE(SUM(run_cap_usd) FILTER (WHERE finished_at IS NULL), 0) AS reserved \
           FROM strategy_brief_runs",
    )
    .bind(since)
    .fetch_one(pool)
    .await?;
    Ok((r.try_get("spent")?, r.try_get("reserved")?))
}

pub enum Claim {
    Work {
        brief: Box<BriefRow>,
        run_id: i64,
        remaining: Decimal,
    },
    Nothing,
    BudgetExhausted {
        spent: Decimal,
        reserved: Decimal,
        cap: Decimal,
    },
}

/// Claim the oldest queued, unexpired brief for one run of at most
/// `run_cap`. Refused when the day's spend, plus every in-flight run's cap,
/// plus this cap would pass the daily cap.
pub async fn claim(
    pool: &PgPool,
    run_cap: Decimal,
    daily_cap: Decimal,
    day_start: DateTime<Utc>,
    lease_secs: i64,
) -> Result<Claim, BriefDbError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(CLAIM_LOCK)
        .execute(&mut *tx)
        .await?;
    let r = sqlx::query(
        "SELECT COALESCE(SUM(cost_usd) FILTER (WHERE started_at >= $1), 0) AS spent, \
                COALESCE(SUM(run_cap_usd) FILTER (WHERE finished_at IS NULL), 0) AS reserved \
           FROM strategy_brief_runs",
    )
    .bind(day_start)
    .fetch_one(&mut *tx)
    .await?;
    let (spent, reserved): (Decimal, Decimal) = (r.try_get("spent")?, r.try_get("reserved")?);
    if spent + reserved + run_cap > daily_cap {
        return Ok(Claim::BudgetExhausted {
            spent,
            reserved,
            cap: daily_cap,
        });
    }
    // A brief on a followed equity waits until its history is loaded
    // (DECISIONS 23): the gate could not backtest it before, so a run would
    // be spent for nothing. A registry instrument is never in the set.
    let Some(row) = sqlx::query(&format!(
        "SELECT {COLS} FROM strategy_briefs b \
          WHERE status = 'queued' AND expires_at > now() \
            AND NOT EXISTS (SELECT 1 FROM followed_equities f \
                            WHERE f.instrument_id = b.instrument_id \
                              AND f.history_state <> 'loaded') \
          ORDER BY created_at, id LIMIT 1 FOR UPDATE SKIP LOCKED"
    ))
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(Claim::Nothing);
    };
    let brief = brief_from(&row)?;
    let next = state::next(brief.status(), brief.status_reason.as_deref(), Event::Claim)
        .map_err(BriefDbError::Invalid)?;
    let run_id: i64 = sqlx::query_scalar(
        "INSERT INTO strategy_brief_runs (brief_id, run_cap_usd) VALUES ($1, $2) RETURNING run_id",
    )
    .bind(&brief.id)
    .bind(run_cap)
    .fetch_one(&mut *tx)
    .await?;
    let row = sqlx::query(&format!(
        "UPDATE strategy_briefs SET status = $2, status_reason = NULL, attempts = attempts + 1, \
           current_run_id = $3, lease_until = now() + make_interval(secs => $4), updated_at = now() \
         WHERE id = $1 RETURNING {COLS}"
    ))
    .bind(&brief.id)
    .bind(next.to.as_str())
    .bind(run_id)
    .bind(lease_secs as f64)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Claim::Work {
        brief: Box::new(brief_from(&row)?),
        run_id,
        remaining: (daily_cap - spent - reserved - run_cap).max(Decimal::ZERO),
    })
}

async fn lock(tx: &mut Transaction<'_, Postgres>, id: &str) -> Result<BriefRow, BriefDbError> {
    let row = sqlx::query(&format!(
        "SELECT {COLS} FROM strategy_briefs WHERE id = $1 FOR UPDATE"
    ))
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(BriefDbError::NotFound)?;
    Ok(brief_from(&row)?)
}

async fn run_in(
    tx: &mut Transaction<'_, Postgres>,
    brief_id: &str,
    run_id: i64,
) -> Result<RunRow, BriefDbError> {
    let row = sqlx::query(&format!(
        "SELECT {RUN_COLS} FROM strategy_brief_runs WHERE run_id = $1 AND brief_id = $2 FOR UPDATE"
    ))
    .bind(run_id)
    .bind(brief_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(BriefDbError::NotCurrentRun(run_id))?;
    Ok(run_from(&row)?)
}

/// Extend the lease of the brief's current run. `false` when the run is not
/// the one authoring it any more (the sweep moved on).
pub async fn heartbeat(
    pool: &PgPool,
    id: &str,
    run_id: i64,
    lease_secs: i64,
) -> Result<bool, sqlx::Error> {
    let n = sqlx::query(
        "UPDATE strategy_briefs SET lease_until = now() + make_interval(secs => $3), updated_at = now() \
          WHERE id = $1 AND current_run_id = $2 AND status = 'authoring'",
    )
    .bind(id)
    .bind(run_id)
    .bind(lease_secs as f64)
    .execute(pool)
    .await?
    .rows_affected();
    Ok(n == 1)
}

// ---------- the registry's own answer ----------

/// core-api's own verdict on `(strategy_id, version)`: the registry status,
/// the newest promotion record's verdict and violation kinds, and whether it
/// is the active version. `None` when no such version exists.
pub async fn registry_outcome(
    pool: &PgPool,
    strategy_id: &str,
    version: i32,
) -> Result<Option<RegistryVerdictView>, sqlx::Error> {
    let Some(r) = sqlx::query(
        "SELECT s.status, \
                (SELECT verdict FROM strategy_promotions p WHERE p.id = s.id AND p.version = s.version \
                  ORDER BY promotion_id DESC LIMIT 1) AS verdict, \
                (SELECT report->'violations' FROM strategy_promotions p WHERE p.id = s.id AND p.version = s.version \
                  ORDER BY promotion_id DESC LIMIT 1) AS violations, \
                EXISTS (SELECT 1 FROM strategy_active_versions a WHERE a.id = s.id AND a.version = s.version) AS active \
           FROM strategies s WHERE s.id = $1 AND s.version = $2",
    )
    .bind(strategy_id)
    .bind(version)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };
    let status: i16 = r.try_get("status")?;
    let verdict: Option<i16> = r.try_get("verdict")?;
    let violations: Option<serde_json::Value> = r.try_get("violations")?;
    Ok(Some(RegistryVerdictView {
        strategy_id: strategy_id.to_string(),
        version,
        status: match status {
            0 => "candidate",
            1 => "approved",
            2 => "rejected",
            3 => "retired",
            _ => "unknown",
        }
        .to_string(),
        verdict: verdict.map(|v| if v == 0 { "Pass" } else { "Fail" }.to_string()),
        violations: violation_kinds(violations.as_ref()),
        active: r.try_get("active")?,
    }))
}

/// The variant names of an externally-tagged violation list:
/// `["MinTrades", {"StatedNeqRecomputed": {...}}]` -> both names.
pub fn violation_kinds(v: Option<&serde_json::Value>) -> Vec<String> {
    v.and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| match x {
                    serde_json::Value::String(s) => Some(s.clone()),
                    serde_json::Value::Object(m) => m.keys().next().cloned(),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Why a reported version is not this brief's.
pub mod version_refusal {
    pub const OTHER_LINEAGE: &str = "the version belongs to another lineage";
    pub const NOT_FOUND: &str = "no such version in the registry";
    pub const PREDATES_RUN: &str = "the version was registered before this run started";
    pub const OTHER_INSTRUMENT: &str = "the version's spec does not trade this brief's instrument";
    pub const TAKEN: &str = "another run already reported this version";
}

/// Check that `(strategy_id, version)` is what this run registered, and
/// return a contradiction with the brief worth flagging (a short spec on a
/// long-only brief).
async fn check_version(
    tx: &mut Transaction<'_, Postgres>,
    brief: &BriefRow,
    run: &RunRow,
    strategy_id: &str,
    version: i32,
) -> Result<Option<&'static str>, BriefDbError> {
    if strategy_id != brief.strategy_id {
        return Err(BriefDbError::Version(version_refusal::OTHER_LINEAGE));
    }
    let row = sqlx::query("SELECT spec, created_at FROM strategies WHERE id = $1 AND version = $2")
        .bind(strategy_id)
        .bind(version)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(BriefDbError::Version(version_refusal::NOT_FOUND))?;
    let created: DateTime<Utc> = row.try_get("created_at")?;
    if created < run.started_at {
        return Err(BriefDbError::Version(version_refusal::PREDATES_RUN));
    }
    let spec: serde_json::Value = row.try_get("spec")?;
    if spec_instrument(&spec).as_deref() != Some(brief.instrument_id.as_str()) {
        return Err(BriefDbError::Version(version_refusal::OTHER_INSTRUMENT));
    }
    let taken: Option<i64> = sqlx::query_scalar(
        "SELECT run_id FROM strategy_brief_runs WHERE strategy_id = $1 AND strategy_version = $2 AND run_id <> $3",
    )
    .bind(strategy_id)
    .bind(version)
    .bind(run.run_id)
    .fetch_optional(&mut **tx)
    .await?;
    if taken.is_some() {
        return Err(BriefDbError::Version(version_refusal::TAKEN));
    }
    let short = contracts::spec::parse_any(&spec.to_string())
        .map(|s| s.side() == contracts::spec::SpecSide::Short)
        .unwrap_or(false);
    Ok((brief.long_only && short).then_some("short_side_on_long_only"))
}

/// The worker registered a version: attach it to the run and extend the lease.
pub async fn attach_version(
    pool: &PgPool,
    id: &str,
    run_id: i64,
    strategy_id: &str,
    version: i32,
    lease_secs: i64,
) -> Result<(), BriefDbError> {
    let mut tx = pool.begin().await?;
    let brief = lock(&mut tx, id).await?;
    let run = run_in(&mut tx, id, run_id).await?;
    if brief.current_run_id != Some(run_id) || run.finished_at.is_some() {
        return Err(BriefDbError::NotCurrentRun(run_id));
    }
    let check = check_version(&mut tx, &brief, &run, strategy_id, version).await?;
    sqlx::query(
        "UPDATE strategy_brief_runs SET strategy_id = $2, strategy_version = $3, \
           registered_at = COALESCE(registered_at, now()), brief_check = $4 WHERE run_id = $1",
    )
    .bind(run_id)
    .bind(strategy_id)
    .bind(version)
    .bind(check)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE strategy_briefs SET lease_until = now() + make_interval(secs => $2), updated_at = now() WHERE id = $1",
    )
    .bind(id)
    .bind(lease_secs as f64)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// What the worker reports about one run, whatever its outcome.
#[derive(Debug, Clone, Default)]
pub struct RunReport {
    pub cost_usd: Decimal,
    pub tokens_in: Option<i64>,
    pub tokens_out: Option<i64>,
    pub models: Option<serde_json::Value>,
    pub transcript: Option<serde_json::Value>,
    pub runner_verdict: Option<String>,
    pub error: Option<String>,
    pub error_class: Option<String>,
    pub fingerprint: Option<contracts::run_fingerprint::RunFingerprint>,
}

/// Record a run's figures and outcome. Idempotent: a finished run is
/// rewritten only when its cost was an estimate (a lapse the worker later
/// reported), so a replayed report changes nothing and a late real cost
/// replaces the estimate.
async fn finish_run(
    tx: &mut Transaction<'_, Postgres>,
    run_id: i64,
    outcome: &str,
    r: &RunReport,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE strategy_brief_runs SET finished_at = COALESCE(finished_at, now()), outcome = $2, \
           cost_usd = $3, cost_estimated = false, tokens_in = $4, tokens_out = $5, models = $6, \
           transcript = $7, runner_verdict = $8, error = $9, error_class = $10, \
           fingerprint = $11 \
         WHERE run_id = $1 AND (finished_at IS NULL OR cost_estimated)",
    )
    .bind(run_id)
    .bind(outcome)
    .bind(r.cost_usd)
    .bind(r.tokens_in)
    .bind(r.tokens_out)
    .bind(&r.models)
    .bind(&r.transcript)
    .bind(&r.runner_verdict)
    .bind(&r.error)
    .bind(&r.error_class)
    .bind(r.fingerprint.as_ref().map(sqlx::types::Json))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Apply a transition. A brief going back to the queue gets at least
/// `requeue_for` before it expires: its expiry means "nobody claimed it",
/// and a retry that inherits an expiry already past would be lost unseen.
async fn move_to(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
    next: state::Next,
    requeue_for: chrono::Duration,
) -> Result<BriefRow, sqlx::Error> {
    let terminal = !matches!(next.to, BriefStatus::Queued | BriefStatus::Authoring);
    let row = sqlx::query(&format!(
        "UPDATE strategy_briefs SET status = $2, status_reason = $3, updated_at = now(), \
           lease_until = CASE WHEN $2 = 'authoring' THEN lease_until ELSE NULL END, \
           current_run_id = CASE WHEN $2 = 'authoring' THEN current_run_id ELSE NULL END, \
           finished_at = CASE WHEN $4 THEN COALESCE(finished_at, now()) ELSE NULL END, \
           expires_at = CASE WHEN $2 = 'queued' THEN GREATEST(expires_at, $5) ELSE expires_at END \
         WHERE id = $1 RETURNING {COLS}"
    ))
    .bind(id)
    .bind(next.to.as_str())
    .bind(next.reason)
    .bind(terminal)
    .bind(Utc::now() + requeue_for)
    .fetch_one(&mut **tx)
    .await?;
    brief_from(&row)
}

/// The retry policy a failure or a lapse is resolved under.
#[derive(Debug, Clone, Copy)]
pub struct Retry {
    pub max_attempts: i16,
    /// How long a re-queued brief waits for a claim before it expires.
    pub requeue_for: chrono::Duration,
}

/// A version of `strategy_id` registered at or after `since` that no other
/// run has claimed: what a run registered when core-api never heard
/// `/registered` from it. Read before a failed or lapsed run is resolved,
/// so a registered version is never followed by a second authoring run.
async fn unreported_version(
    tx: &mut Transaction<'_, Postgres>,
    strategy_id: &str,
    since: DateTime<Utc>,
    run_id: i64,
) -> Result<Option<i32>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT s.version FROM strategies s WHERE s.id = $1 AND s.created_at >= $2 \
           AND NOT EXISTS (SELECT 1 FROM strategy_brief_runs r \
                            WHERE r.strategy_id = s.id AND r.strategy_version = s.version AND r.run_id <> $3) \
         ORDER BY s.version DESC LIMIT 1",
    )
    .bind(strategy_id)
    .bind(since)
    .bind(run_id)
    .fetch_optional(&mut **tx)
    .await
}

/// Make sure `run` carries any version it registered, and say whether it
/// registered one. `reported` is the worker's own word on a failure; failing
/// that, the registry is read. A version that passes [`check_version`] is
/// attached (so its verdict decides); one that does not still counts as
/// registered, so the brief is never authored again.
async fn settle_version(
    tx: &mut Transaction<'_, Postgres>,
    brief: &BriefRow,
    run: &mut RunRow,
    reported: Option<i32>,
) -> Result<bool, BriefDbError> {
    if run.strategy_version.is_some() {
        return Ok(true);
    }
    let found = match reported {
        Some(v) => Some(v),
        None => unreported_version(tx, &brief.strategy_id, run.started_at, run.run_id).await?,
    };
    let Some(version) = found else {
        return Ok(false);
    };
    match check_version(tx, brief, run, &brief.strategy_id, version).await {
        Ok(check) => {
            sqlx::query(
                "UPDATE strategy_brief_runs SET strategy_id = $2, strategy_version = $3, \
                   registered_at = COALESCE(registered_at, now()), brief_check = $4 WHERE run_id = $1",
            )
            .bind(run.run_id)
            .bind(&brief.strategy_id)
            .bind(version)
            .bind(check)
            .execute(&mut **tx)
            .await?;
            run.strategy_id = Some(brief.strategy_id.clone());
            run.strategy_version = Some(version);
        }
        Err(BriefDbError::Version(why)) => {
            tracing::warn!(brief = %brief.id, run_id = run.run_id, version, why, "a version this run may have registered is not attachable; the brief is not authored again");
        }
        Err(e) => return Err(e),
    }
    Ok(true)
}

/// The worker's result for a run that registered `(strategy_id, version)`:
/// the run's cost is recorded first, then the brief reads core-api's own
/// promotion record. A promotion means done; none means the version was
/// never judged (`unpromoted`), which fails the brief.
pub async fn report_result(
    pool: &PgPool,
    id: &str,
    run_id: i64,
    strategy_id: &str,
    version: i32,
    report: &RunReport,
) -> Result<(BriefRow, Option<RegistryVerdictView>), BriefDbError> {
    let mut tx = pool.begin().await?;
    let brief = lock(&mut tx, id).await?;
    let run = run_in(&mut tx, id, run_id).await?;
    let check = match (run.strategy_id.as_deref(), run.strategy_version) {
        // Already checked when /registered attached it; the stored flag stays.
        (Some(s), Some(v)) if s == strategy_id && v == version => None,
        (Some(_), Some(_)) => return Err(BriefDbError::Version(version_refusal::TAKEN)),
        _ => check_version(&mut tx, &brief, &run, strategy_id, version).await?,
    };
    sqlx::query(
        "UPDATE strategy_brief_runs SET strategy_id = $2, strategy_version = $3, \
           registered_at = COALESCE(registered_at, now()), brief_check = COALESCE(brief_check, $4) \
         WHERE run_id = $1",
    )
    .bind(run_id)
    .bind(strategy_id)
    .bind(version)
    .bind(check)
    .execute(&mut *tx)
    .await?;
    let verdict = registry_outcome_tx(&mut tx, strategy_id, version).await?;
    let judged = verdict.as_ref().is_some_and(|v| v.verdict.is_some());
    let outcome = match verdict.as_ref().and_then(|v| v.verdict.as_deref()) {
        Some("Pass") => contracts::brief_ops::run_outcome::APPROVED,
        Some(_) => contracts::brief_ops::run_outcome::REJECTED,
        None => contracts::brief_ops::run_outcome::UNPROMOTED,
    };
    finish_run(&mut tx, run_id, outcome, report).await?;
    let row = match report_next(&brief, run_id, Event::Result { judged }) {
        Some(n) => move_to(&mut tx, id, n, chrono::Duration::zero()).await?,
        // A replay, or a late report the brief has moved past: the run's
        // figures are recorded above, the brief stays as it is.
        None => brief,
    };
    tx.commit().await?;
    Ok((row, verdict))
}

/// The move a run's report may make. None when another run holds the brief
/// now (that run's own reports decide), or when the brief cannot take the
/// event (a replay, or a report the brief has moved past). A report's
/// figures are recorded either way: spend is spend.
fn report_next(brief: &BriefRow, run_id: i64, event: Event) -> Option<state::Next> {
    if brief.status() == BriefStatus::Authoring && brief.current_run_id != Some(run_id) {
        return None;
    }
    state::next(brief.status(), brief.status_reason.as_deref(), event).ok()
}

async fn registry_outcome_tx(
    tx: &mut Transaction<'_, Postgres>,
    strategy_id: &str,
    version: i32,
) -> Result<Option<RegistryVerdictView>, sqlx::Error> {
    let r = sqlx::query(
        "SELECT (SELECT verdict FROM strategy_promotions p WHERE p.id = $1 AND p.version = $2 \
                  ORDER BY promotion_id DESC LIMIT 1) AS verdict, \
                (SELECT report->'violations' FROM strategy_promotions p WHERE p.id = $1 AND p.version = $2 \
                  ORDER BY promotion_id DESC LIMIT 1) AS violations, \
                (SELECT status FROM strategies WHERE id = $1 AND version = $2) AS status",
    )
    .bind(strategy_id)
    .bind(version)
    .fetch_one(&mut **tx)
    .await?;
    let status: Option<i16> = r.try_get("status")?;
    let Some(status) = status else {
        return Ok(None);
    };
    let verdict: Option<i16> = r.try_get("verdict")?;
    let violations: Option<serde_json::Value> = r.try_get("violations")?;
    Ok(Some(RegistryVerdictView {
        strategy_id: strategy_id.to_string(),
        version,
        status: ["candidate", "approved", "rejected", "retired"]
            .get(status as usize)
            .unwrap_or(&"unknown")
            .to_string(),
        verdict: verdict.map(|v| if v == 0 { "Pass" } else { "Fail" }.to_string()),
        violations: violation_kinds(violations.as_ref()),
        active: false,
    }))
}

/// The worker's failure report. If the run already registered a version,
/// the brief is never re-queued: core-api's own record decides, done when
/// judged.
#[allow(clippy::too_many_arguments)]
pub async fn report_fail(
    pool: &PgPool,
    id: &str,
    run_id: i64,
    budget: bool,
    retryable: bool,
    retry: Retry,
    reported_version: Option<i32>,
    report: &RunReport,
) -> Result<BriefRow, BriefDbError> {
    let mut tx = pool.begin().await?;
    let brief = lock(&mut tx, id).await?;
    let mut run = run_in(&mut tx, id, run_id).await?;
    let registered = settle_version(&mut tx, &brief, &mut run, reported_version).await?;
    let judged = match (run.strategy_id.as_deref(), run.strategy_version) {
        (Some(s), Some(v)) => registry_outcome_tx(&mut tx, s, v)
            .await?
            .is_some_and(|o| o.verdict.is_some()),
        _ => false,
    };
    let outcome = if budget {
        contracts::brief_ops::run_outcome::BUDGET
    } else {
        contracts::brief_ops::run_outcome::FAILED
    };
    finish_run(&mut tx, run_id, outcome, report).await?;
    let event = if judged {
        Event::Result { judged: true }
    } else if brief.current_run_id == Some(run_id) {
        Event::Fail {
            registered,
            retryable: retryable && !budget,
            attempts: brief.attempts,
            max: retry.max_attempts,
        }
    } else {
        // A late failure for a run the sweep already moved past: the figures
        // are recorded, the brief's state is not this run's to change.
        tx.commit().await?;
        return Ok(brief);
    };
    let row = match report_next(&brief, run_id, event) {
        Some(n) => move_to(&mut tx, id, n, retry.requeue_for).await?,
        None => brief,
    };
    tx.commit().await?;
    Ok(row)
}

pub async fn cancel(pool: &PgPool, id: &str, by: &str) -> Result<BriefRow, BriefDbError> {
    let mut tx = pool.begin().await?;
    let brief = lock(&mut tx, id).await?;
    let next = state::next(
        brief.status(),
        brief.status_reason.as_deref(),
        Event::Cancel,
    )
    .map_err(BriefDbError::Invalid)?;
    let row = move_to(&mut tx, id, next, chrono::Duration::zero()).await?;
    sqlx::query("UPDATE strategy_briefs SET cancelled_by = $2 WHERE id = $1")
        .bind(id)
        .bind(by)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(row)
}

// ---------- sweep ----------

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SweepStats {
    pub expired: u64,
    pub lapsed: u64,
}

/// Expire queued briefs past their age, and resolve authoring briefs whose
/// lease lapsed: from core-api's own record when the run registered a
/// version, otherwise re-queued or failed by attempts. A lapsed run is
/// counted at its cap until (if ever) it reports.
pub async fn sweep(pool: &PgPool, retry: Retry) -> Result<SweepStats, BriefDbError> {
    let mut stats = SweepStats::default();
    let expired: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM strategy_briefs WHERE status = 'queued' AND expires_at <= now()",
    )
    .fetch_all(pool)
    .await?;
    for id in expired {
        let mut tx = pool.begin().await?;
        let brief = lock(&mut tx, &id).await?;
        if let Ok(n) = state::next(brief.status(), None, Event::Expire) {
            if brief.expires_at <= Utc::now() {
                move_to(&mut tx, &id, n, chrono::Duration::zero()).await?;
                stats.expired += 1;
            }
        }
        tx.commit().await?;
    }
    let lapsed: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM strategy_briefs WHERE status = 'authoring' AND lease_until < now()",
    )
    .fetch_all(pool)
    .await?;
    for id in lapsed {
        let mut tx = pool.begin().await?;
        let brief = lock(&mut tx, &id).await?;
        if brief.status() != BriefStatus::Authoring
            || brief.lease_until.is_some_and(|l| l >= Utc::now())
        {
            tx.commit().await?;
            continue;
        }
        let mut run = match brief.current_run_id {
            Some(r) => run_in(&mut tx, &id, r).await.ok(),
            None => None,
        };
        let registered = match run.as_mut() {
            Some(r) => settle_version(&mut tx, &brief, r, None).await?,
            None => false,
        };
        let judged = match run
            .as_ref()
            .and_then(|r| r.strategy_id.clone().zip(r.strategy_version))
        {
            Some((s, v)) => registry_outcome_tx(&mut tx, &s, v)
                .await?
                .is_some_and(|o| o.verdict.is_some()),
            None => false,
        };
        if let Some(r) = &run {
            sqlx::query(
                "UPDATE strategy_brief_runs SET finished_at = now(), outcome = 'lapsed', \
                   cost_usd = GREATEST(cost_usd, run_cap_usd), cost_estimated = true, \
                   error_class = 'lease_lapsed' \
                 WHERE run_id = $1 AND finished_at IS NULL",
            )
            .bind(r.run_id)
            .execute(&mut *tx)
            .await?;
        }
        let next = state::next(
            brief.status(),
            None,
            Event::LeaseLapsed {
                registered,
                judged,
                attempts: brief.attempts,
                max: retry.max_attempts,
            },
        )
        .map_err(BriefDbError::Invalid)?;
        move_to(&mut tx, &id, next, retry.requeue_for).await?;
        stats.lapsed += 1;
        tx.commit().await?;
    }
    Ok(stats)
}

// ---------- reads ----------

pub async fn get(pool: &PgPool, id: &str) -> Result<Option<BriefRow>, sqlx::Error> {
    sqlx::query(&format!("SELECT {COLS} FROM strategy_briefs WHERE id = $1"))
        .bind(id)
        .fetch_optional(pool)
        .await?
        .as_ref()
        .map(brief_from)
        .transpose()
}

/// A brief's runs, newest first. `transcript` is read only when asked for:
/// a list needs the figures, not every run's turns.
pub async fn runs_of(
    pool: &PgPool,
    id: &str,
    with_transcript: bool,
) -> Result<Vec<RunRow>, sqlx::Error> {
    let cols = if with_transcript {
        RUN_COLS.to_string()
    } else {
        RUN_COLS.replace("transcript,", "NULL::jsonb AS transcript,")
    };
    sqlx::query(&format!(
        "SELECT {cols} FROM strategy_brief_runs WHERE brief_id = $1 ORDER BY run_id DESC"
    ))
    .bind(id)
    .fetch_all(pool)
    .await?
    .iter()
    .map(run_from)
    .collect()
}

/// Briefs newest first. `open` / `terminal` / `all`.
pub async fn list(pool: &PgPool, filter: &str, limit: i64) -> Result<Vec<BriefRow>, sqlx::Error> {
    let cond = match filter {
        "open" => "WHERE status IN ('queued', 'authoring')",
        "terminal" => "WHERE status NOT IN ('queued', 'authoring')",
        _ => "",
    };
    sqlx::query(&format!(
        "SELECT {COLS} FROM strategy_briefs {cond} ORDER BY created_at DESC, id DESC LIMIT $1"
    ))
    .bind(limit)
    .fetch_all(pool)
    .await?
    .iter()
    .map(brief_from)
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn violation_kinds_read_both_tagged_shapes() {
        let v = json!(["MinTrades", {"StatedNeqRecomputed": {"field": "rr"}}, 3]);
        assert_eq!(
            violation_kinds(Some(&v)),
            vec!["MinTrades".to_string(), "StatedNeqRecomputed".to_string()]
        );
        assert!(violation_kinds(None).is_empty());
        assert!(violation_kinds(Some(&json!({"a": 1}))).is_empty());
    }

    #[test]
    fn brief_ids_are_ours() {
        let id = new_id();
        assert!(contracts::brief_ops::is_brief_id(&id), "{id}");
    }
}
