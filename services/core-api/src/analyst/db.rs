//! `levels_asks` (migration 0028): one row per "Ask the analyst", which is
//! also the ledger its daily cap reads.
//!
//! Nothing sweeps this table on a timer. Each read and each claim first
//! settles what time has decided ([`settle`]): a queued ask nobody claimed in
//! time is expired, and a claimed one whose lease passed without a report is
//! failed and counted at its cap (what it spent was never reported).

use chrono::{DateTime, Utc};
use contracts::levels_ask::{status, AnalystCheck, AnalystContext, AnalystProposal, AnalystRun};
use rust_decimal::Decimal;
use sqlx::{PgPool, Postgres, Row, Transaction};

/// Serialises claims, so the daily-cap check and the run it admits are one
/// decision, and creates, so the open and daily counts are. The value is this
/// table's own ("lvlasks").
const LOCK: i64 = 0x6c76_6c61_736b_7301;

#[derive(Debug, thiserror::Error)]
pub enum AskDbError {
    #[error("not found")]
    NotFound,
    /// The ask is not in the state the call needs (a result for an ask that
    /// is not claimed: a lapsed or duplicate report).
    #[error("ask is {0}, not claimed")]
    NotClaimed(String),
    #[error(transparent)]
    Sql(#[from] sqlx::Error),
}

#[derive(Debug, Clone)]
pub struct AskRow {
    pub id: String,
    pub instrument_id: String,
    pub side: String,
    pub entry: Decimal,
    pub from_quote: bool,
    pub context: serde_json::Value,
    pub status: String,
    pub created_at: DateTime<Utc>,
    pub cost_usd: Decimal,
    pub model: Option<String>,
    pub proposal: Option<serde_json::Value>,
    pub check_result: Option<serde_json::Value>,
    pub error: Option<String>,
}

const COLS: &str = "id, instrument_id, side, entry, from_quote, context, status, created_at, \
                    cost_usd, model, proposal, check_result, error";

fn row_from(r: &sqlx::postgres::PgRow) -> Result<AskRow, sqlx::Error> {
    Ok(AskRow {
        id: r.try_get("id")?,
        instrument_id: r.try_get("instrument_id")?,
        side: r.try_get("side")?,
        entry: r.try_get("entry")?,
        from_quote: r.try_get("from_quote")?,
        context: r.try_get("context")?,
        status: r.try_get("status")?,
        created_at: r.try_get("created_at")?,
        cost_usd: r.try_get("cost_usd")?,
        model: r.try_get("model")?,
        proposal: r.try_get("proposal")?,
        check_result: r.try_get("check_result")?,
        error: r.try_get("error")?,
    })
}

pub fn new_id() -> String {
    format!("la_{}", uuid::Uuid::new_v4().simple())
}

/// Whether `id` is shaped like an ask's id, so a malformed one is a 404
/// without a query.
pub fn is_ask_id(id: &str) -> bool {
    id.len() == 35
        && id.starts_with("la_")
        && id[3..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Expire queued asks older than `queue_secs`; fail claimed asks whose lease
/// has passed, counting each at its cap.
pub async fn settle(
    tx: &mut Transaction<'_, Postgres>,
    queue_secs: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE levels_asks SET status = 'expired', finished_at = now(), \
                error = 'nobody claimed it in time' \
          WHERE status = 'queued' AND created_at < now() - make_interval(secs => $1)",
    )
    .bind(queue_secs as f64)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "UPDATE levels_asks SET status = 'failed', finished_at = now(), \
                error = 'the analyst did not report in time', \
                cost_usd = GREATEST(cost_usd, COALESCE(run_cap_usd, 0)), cost_estimated = true \
          WHERE status = 'claimed' AND lease_until < now()",
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Why a create was refused before anything was queued.
#[derive(Debug, PartialEq, Eq)]
pub enum CreateRefused {
    TooManyOpen { open: i64, max: i64 },
    DailyMax { today: i64, max: i64 },
}

pub struct NewAsk<'a> {
    pub instrument_id: &'a str,
    pub side: &'a str,
    pub entry: Decimal,
    pub from_quote: bool,
    pub context: &'a AnalystContext,
    pub created_by: &'a str,
}

/// Queue an ask, within the open and per-day limits.
pub async fn create(
    pool: &PgPool,
    ask: NewAsk<'_>,
    max_open: i64,
    daily_max: i64,
    day_start: DateTime<Utc>,
    queue_secs: i64,
) -> Result<Result<AskRow, CreateRefused>, AskDbError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(LOCK)
        .execute(&mut *tx)
        .await?;
    settle(&mut tx, queue_secs).await?;
    let r = sqlx::query(
        "SELECT COUNT(*) FILTER (WHERE status IN ('queued', 'claimed')) AS open, \
                COUNT(*) FILTER (WHERE created_at >= $1) AS today \
           FROM levels_asks",
    )
    .bind(day_start)
    .fetch_one(&mut *tx)
    .await?;
    let (open, today): (i64, i64) = (r.try_get("open")?, r.try_get("today")?);
    if open >= max_open {
        return Ok(Err(CreateRefused::TooManyOpen {
            open,
            max: max_open,
        }));
    }
    if today >= daily_max {
        return Ok(Err(CreateRefused::DailyMax {
            today,
            max: daily_max,
        }));
    }
    let context = serde_json::to_value(ask.context).map_err(|e| sqlx::Error::Decode(e.into()))?;
    let row = sqlx::query(&format!(
        "INSERT INTO levels_asks (id, instrument_id, side, entry, from_quote, context, created_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING {COLS}"
    ))
    .bind(new_id())
    .bind(ask.instrument_id)
    .bind(ask.side)
    .bind(ask.entry)
    .bind(ask.from_quote)
    .bind(context)
    .bind(ask.created_by)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Ok(row_from(&row)?))
}

/// One ask, after settling what time has decided.
pub async fn get(pool: &PgPool, id: &str, queue_secs: i64) -> Result<AskRow, AskDbError> {
    let mut tx = pool.begin().await?;
    settle(&mut tx, queue_secs).await?;
    let row = sqlx::query(&format!("SELECT {COLS} FROM levels_asks WHERE id = $1"))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(AskDbError::NotFound)?;
    tx.commit().await?;
    Ok(row_from(&row)?)
}

pub enum Claim {
    Nothing,
    BudgetExhausted {
        spent: Decimal,
        reserved: Decimal,
        cap: Decimal,
    },
    Work {
        ask: Box<AskRow>,
        remaining: Decimal,
    },
}

/// Claim the oldest queued ask for one run of at most `run_cap`. Refused when
/// the day's spend, plus every claimed ask's cap, plus this cap would pass the
/// daily cap.
pub async fn claim(
    pool: &PgPool,
    run_cap: Decimal,
    daily_cap: Decimal,
    day_start: DateTime<Utc>,
    queue_secs: i64,
    lease_secs: i64,
) -> Result<Claim, AskDbError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(LOCK)
        .execute(&mut *tx)
        .await?;
    settle(&mut tx, queue_secs).await?;
    let r = sqlx::query(
        "SELECT COALESCE(SUM(cost_usd) FILTER (WHERE created_at >= $1 AND status <> 'claimed'), 0) AS spent, \
                COALESCE(SUM(run_cap_usd) FILTER (WHERE status = 'claimed'), 0) AS reserved \
           FROM levels_asks",
    )
    .bind(day_start)
    .fetch_one(&mut *tx)
    .await?;
    let (spent, reserved): (Decimal, Decimal) = (r.try_get("spent")?, r.try_get("reserved")?);
    if spent + reserved + run_cap > daily_cap {
        tx.commit().await?;
        return Ok(Claim::BudgetExhausted {
            spent,
            reserved,
            cap: daily_cap,
        });
    }
    let row = sqlx::query(&format!(
        "UPDATE levels_asks SET status = 'claimed', claimed_at = now(), run_cap_usd = $1, \
                lease_until = now() + make_interval(secs => $2) \
          WHERE id = (SELECT id FROM levels_asks WHERE status = 'queued' \
                       ORDER BY created_at, id LIMIT 1 FOR UPDATE SKIP LOCKED) \
         RETURNING {COLS}"
    ))
    .bind(run_cap)
    .bind(lease_secs as f64)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(match row {
        None => Claim::Nothing,
        Some(row) => Claim::Work {
            ask: Box::new(row_from(&row)?),
            remaining: (daily_cap - spent - reserved - run_cap).max(Decimal::ZERO),
        },
    })
}

/// Record a claimed ask's answer and core-api's check of it.
pub async fn report_result(
    pool: &PgPool,
    id: &str,
    run: &AnalystRun,
    proposal: &AnalystProposal,
    check: &AnalystCheck,
) -> Result<AskRow, AskDbError> {
    finish(
        pool,
        id,
        run,
        status::DONE,
        Some(serde_json::to_value(proposal).map_err(|e| sqlx::Error::Decode(e.into()))?),
        Some(serde_json::to_value(check).map_err(|e| sqlx::Error::Decode(e.into()))?),
        None,
    )
    .await
}

/// Record a claimed ask the analyst could not answer.
pub async fn report_fail(
    pool: &PgPool,
    id: &str,
    run: &AnalystRun,
    error: &str,
) -> Result<AskRow, AskDbError> {
    finish(pool, id, run, status::FAILED, None, None, Some(error)).await
}

async fn finish(
    pool: &PgPool,
    id: &str,
    run: &AnalystRun,
    to: &str,
    proposal: Option<serde_json::Value>,
    check: Option<serde_json::Value>,
    error: Option<&str>,
) -> Result<AskRow, AskDbError> {
    let mut tx = pool.begin().await?;
    let st: Option<String> =
        sqlx::query_scalar("SELECT status FROM levels_asks WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    match st.as_deref() {
        None => return Err(AskDbError::NotFound),
        Some(status::CLAIMED) => {}
        Some(other) => return Err(AskDbError::NotClaimed(other.to_string())),
    }
    let row = sqlx::query(&format!(
        "UPDATE levels_asks SET status = $2, finished_at = now(), cost_usd = $3, tokens_in = $4, \
                tokens_out = $5, model = $6, proposal = $7, check_result = $8, error = $9, \
                fingerprint = $10 \
          WHERE id = $1 RETURNING {COLS}"
    ))
    .bind(id)
    .bind(to)
    .bind(run.cost_usd.max(Decimal::ZERO))
    .bind(run.tokens_in)
    .bind(run.tokens_out)
    .bind(run.model.as_deref())
    .bind(proposal)
    .bind(check)
    .bind(error)
    .bind(run.fingerprint.as_ref().map(sqlx::types::Json))
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(row_from(&row)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_minted_in_the_shape_they_are_checked_against() {
        let id = new_id();
        assert!(is_ask_id(&id), "{id}");
        assert!(!is_ask_id("la_xyz"));
        assert!(!is_ask_id(&id.to_uppercase()));
        assert!(!is_ask_id(&format!("lb_{}", &id[3..])));
    }
}
