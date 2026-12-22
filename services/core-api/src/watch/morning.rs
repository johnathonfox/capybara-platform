//! The daily brief (DECISIONS 45, W6): once a Pacific day, from
//! `WATCH_MORNING_HOUR_PT` (5:00), core-api freezes a snapshot of what the
//! watch already said (scores, board, the last day's events, triaged news,
//! sweep reads and recommendations with their grades on the composite) and
//! agent-runner's morning worker writes it up. Up to three attempts a day,
//! ten minutes apart; the first finished one is the day's brief.
//!
//! The brief is a report, not a call: it holds no action and nothing is
//! graded or recommended from it. As in the sweep, no vendor headline and
//! no SOXL price reaches the model.

use chrono::{DateTime, Duration, NaiveDate, Timelike, Utc};
use chrono_tz::America::Los_Angeles;
use contracts::run_fingerprint::RunFingerprint;
use contracts::watch::{
    clip, MorningBrief, MorningClaim, MorningInput, MorningOutput, MorningReport, WatchBoard,
    MORNING_HEADLINE_CHARS, MORNING_ITEM_CHARS, MORNING_LIST_MAX, MORNING_SUMMARY_CHARS,
};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use sqlx::{PgPool, Row};

use super::db::{self, LOCK};
use super::sweep::{board_rows, earnings_section, flow_symbols, flows, fund_symbol, iso, ts_ns};

/// Attempts a day, and the wait between them.
pub const MAX_ATTEMPTS: i64 = 3;
pub const RETRY_MINS: i64 = 10;

#[derive(Debug, Clone)]
pub struct MorningConfig {
    pub enabled: bool,
    /// The Pacific hour from which the day's brief is due.
    pub hour_pt: u32,
    pub lease_secs: i64,
}

#[derive(Debug, thiserror::Error)]
pub enum MorningError {
    #[error("not found")]
    NotFound,
    #[error("brief is {0}, not claimed")]
    NotClaimed(String),
    #[error("{0}")]
    Bad(String),
    #[error(transparent)]
    Sql(#[from] sqlx::Error),
}

#[derive(Debug)]
pub enum Claim {
    NotDue,
    BudgetExhausted {
        spent: Decimal,
        reserved: Decimal,
        cap: Decimal,
    },
    Work(Box<MorningClaim>),
}

/// The Pacific date at `now`.
pub fn pt_day(now: DateTime<Utc>) -> NaiveDate {
    now.with_timezone(&Los_Angeles).date_naive()
}

/// Whether today's brief is due: past the hour, none done today, fewer than
/// the most attempts, and the last attempt long enough ago.
pub fn due(
    now: DateTime<Utc>,
    hour_pt: u32,
    done_today: bool,
    attempts_today: i64,
    last_attempt: Option<DateTime<Utc>>,
) -> bool {
    let local = now.with_timezone(&Los_Angeles);
    local.hour() >= hour_pt
        && !done_today
        && attempts_today < MAX_ATTEMPTS
        && last_attempt.is_none_or(|t| now - t >= Duration::minutes(RETRY_MINS))
}

pub async fn claim(
    pool: &PgPool,
    cfg: &MorningConfig,
    run_cap: Decimal,
    daily_cap: Decimal,
    day_start: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<Claim, MorningError> {
    let day = pt_day(now);
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(LOCK)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE watch_morning SET state = 'failed', cost_usd = run_cap_usd, \
                error = 'lease_lapsed', finished_at = now() \
          WHERE state = 'claimed' AND lease_until < now()",
    )
    .execute(&mut *tx)
    .await?;
    let r = sqlx::query(
        "SELECT COUNT(*) AS attempts, \
                COUNT(*) FILTER (WHERE state = 'done') AS done, \
                COUNT(*) FILTER (WHERE state = 'claimed') AS running, \
                MAX(created_at) AS last \
           FROM watch_morning WHERE day = $1",
    )
    .bind(day)
    .fetch_one(&mut *tx)
    .await?;
    let attempts: i64 = r.try_get("attempts")?;
    let done: i64 = r.try_get("done")?;
    let running: i64 = r.try_get("running")?;
    let last: Option<DateTime<Utc>> = r.try_get("last")?;
    if running > 0 || !due(now, cfg.hour_pt, done > 0, attempts, last) {
        tx.commit().await?;
        return Ok(Claim::NotDue);
    }
    let (spent, reserved) = db::spend(&mut tx, day_start).await?;
    if spent + reserved + run_cap > daily_cap {
        tx.commit().await?;
        return Ok(Claim::BudgetExhausted {
            spent,
            reserved,
            cap: daily_cap,
        });
    }
    let input = build_input(&mut tx, day, now).await?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO watch_morning (day, state, input, lease_until, run_cap_usd) \
         VALUES ($1, 'claimed', $2, now() + make_interval(secs => $3), $4) RETURNING id",
    )
    .bind(day)
    .bind(serde_json::to_value(&input).unwrap_or(Value::Null))
    .bind(cfg.lease_secs as f64)
    .bind(run_cap)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Claim::Work(Box::new(MorningClaim {
        id,
        day: day.to_string(),
        input,
    })))
}

async fn build_input(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    day: NaiveDate,
    now: DateTime<Utc>,
) -> Result<MorningInput, sqlx::Error> {
    let since = now - Duration::hours(24);
    let scores: Option<Value> =
        sqlx::query_scalar("SELECT payload FROM watch_scores ORDER BY as_of DESC, id DESC LIMIT 1")
            .fetch_optional(&mut **tx)
            .await?;
    let board: Option<Value> = sqlx::query_scalar("SELECT board FROM watch_board")
        .fetch_optional(&mut **tx)
        .await?;
    let board = board.and_then(|b| serde_json::from_value::<WatchBoard>(b).ok());
    let fund = fund_symbol(board.as_ref());
    let flow_names = flow_symbols(board.as_ref());
    let flows = flows(tx, board.as_ref()).await?;
    let earnings = match board.as_ref() {
        Some(b) => {
            earnings_section(
                tx,
                b,
                now.with_timezone(&chrono_tz::America::New_York)
                    .date_naive(),
            )
            .await?
        }
        None => None,
    };
    let market = board.as_ref().and_then(|b| b.market.clone());
    let fundamentals = match board.as_ref() {
        Some(b) => super::fundamentals::section(
            &db::list_fundamentals(&mut **tx, false).await?,
            &b.weights,
        ),
        None => None,
    };
    let board = board.map(|b| board_rows(&b)).unwrap_or_default();
    // The funds' events only for their volume: their price is never read.
    let events = sqlx::query(
        "SELECT kind, symbol, severity, title, observed_at FROM watch_events \
          WHERE observed_at > $1 AND (kind = 'volume' OR NOT (symbol = ANY($2))) \
          ORDER BY id DESC LIMIT 60",
    )
    .bind(since)
    .bind(&flow_names)
    .fetch_all(&mut **tx)
    .await?
    .iter()
    .map(|r| {
        Ok(json!({
            "kind": r.try_get::<String, _>("kind")?,
            "symbol": r.try_get::<String, _>("symbol")?,
            "severity": r.try_get::<String, _>("severity")?,
            "title": r.try_get::<String, _>("title")?,
            "at": iso(r.try_get("observed_at")?),
        }))
    })
    .collect::<Result<Vec<_>, sqlx::Error>>()?;
    let news = sqlx::query(
        "SELECT symbols, sentiment, impact, note, published_at FROM watch_news \
          WHERE triage_state = 'done' AND published_at > $1 AND impact <> 'none' \
          ORDER BY (impact = 'major') DESC, published_at DESC LIMIT 40",
    )
    .bind(since)
    .fetch_all(&mut **tx)
    .await?
    .iter()
    .map(|r| {
        Ok(json!({
            "symbols": r.try_get::<Vec<String>, _>("symbols")?,
            "sentiment": r.try_get::<Option<String>, _>("sentiment")?,
            "impact": r.try_get::<Option<String>, _>("impact")?,
            "note": r.try_get::<Option<String>, _>("note")?,
            "at": iso(r.try_get("published_at")?),
        }))
    })
    .collect::<Result<Vec<_>, sqlx::Error>>()?;
    let sweeps = sqlx::query(
        "SELECT created_at, tier, output FROM watch_sweeps \
          WHERE state = 'done' AND created_at > $1 \
            AND (version >= 3 OR position(upper($2) in upper(output::text)) = 0) \
          ORDER BY id DESC LIMIT 48",
    )
    .bind(since)
    .bind(&fund)
    .fetch_all(&mut **tx)
    .await?
    .iter()
    .map(|r| {
        let o: Value = r.try_get("output")?;
        Ok(json!({
            "at": iso(r.try_get("created_at")?),
            "tier": r.try_get::<String, _>("tier")?,
            "risk_level": o.get("risk_level"),
            "action": o.get("action"),
            "thesis": o.get("thesis"),
        }))
    })
    .collect::<Result<Vec<_>, sqlx::Error>>()?;
    // Grades on the composite only: SOXL's own move stays out. A sweep read
    // or a "why" from before the sweep's version 3 that names the fund is
    // left out whole (version 1 read SOXL's price); from version 3 a read
    // may name the funds for their flows.
    let recommendations = sqlx::query(
        "SELECT r.source, r.action, r.horizon, r.why, r.issued_at, \
                COALESCE(jsonb_agg(jsonb_build_object('horizon', g.horizon, \
                         'composite_return_pct', g.composite_return_pct, 'hit', g.hit) \
                         ORDER BY g.at) FILTER (WHERE g.rec_id IS NOT NULL), '[]') AS grades \
           FROM watch_recommendations r LEFT JOIN watch_grades g ON g.rec_id = r.id \
           LEFT JOIN watch_sweeps s ON s.recommendation_id = r.id \
          WHERE r.issued_at > $1 \
            AND (s.version >= 3 OR position(upper($2) in upper(r.why)) = 0) \
          GROUP BY r.id ORDER BY r.id DESC LIMIT 20",
    )
    .bind(since)
    .bind(&fund)
    .fetch_all(&mut **tx)
    .await?
    .iter()
    .map(|r| {
        Ok(json!({
            "source": r.try_get::<String, _>("source")?,
            "action": r.try_get::<String, _>("action")?,
            "horizon": r.try_get::<String, _>("horizon")?,
            "why": r.try_get::<String, _>("why")?,
            "at": iso(r.try_get("issued_at")?),
            "grades": r.try_get::<Value, _>("grades")?,
        }))
    })
    .collect::<Result<Vec<_>, sqlx::Error>>()?;
    Ok(MorningInput {
        as_of_ns: ts_ns(now),
        day: day.to_string(),
        scores,
        board,
        events,
        news,
        sweeps,
        recommendations,
        flows,
        earnings,
        market,
        fundamentals,
    })
}

fn clip_list(v: &[String]) -> Vec<String> {
    v.iter()
        .filter(|s| !s.trim().is_empty())
        .take(MORNING_LIST_MAX)
        .map(|s| clip(s, MORNING_ITEM_CHARS))
        .collect()
}

fn clip_output(o: &MorningOutput) -> MorningOutput {
    MorningOutput {
        headline: clip(&o.headline, MORNING_HEADLINE_CHARS),
        summary: clip(&o.summary, MORNING_SUMMARY_CHARS),
        risk_level: o.risk_level.clone(),
        overnight: clip_list(&o.overnight),
        watch_today: clip_list(&o.watch_today),
        risks: clip_list(&o.risks),
    }
}

pub async fn report(pool: &PgPool, id: i64, rep: &MorningReport) -> Result<(), MorningError> {
    rep.output.check().map_err(MorningError::Bad)?;
    let out = clip_output(&rep.output);
    let n = sqlx::query(
        "UPDATE watch_morning SET state = 'done', output = $2, cost_usd = $3, model = $4, \
                fingerprint = $5, \
                finished_at = now(), lease_until = NULL WHERE id = $1 AND state = 'claimed'",
    )
    .bind(id)
    .bind(serde_json::to_value(&out).unwrap_or(Value::Null))
    .bind(rep.cost_usd.max(Decimal::ZERO))
    .bind(rep.model.as_deref().map(|m| clip(m, 80)))
    .bind(rep.fingerprint.as_ref().map(sqlx::types::Json))
    .execute(pool)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(state_err(pool, id).await);
    }
    Ok(())
}

async fn state_err(pool: &PgPool, id: i64) -> MorningError {
    match sqlx::query_scalar::<_, String>("SELECT state FROM watch_morning WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await
    {
        Ok(None) => MorningError::NotFound,
        Ok(Some(s)) => MorningError::NotClaimed(s),
        Err(e) => MorningError::Sql(e),
    }
}

pub async fn fail(
    pool: &PgPool,
    id: i64,
    cost: Decimal,
    error: &str,
    fingerprint: Option<&RunFingerprint>,
) -> Result<(), MorningError> {
    let n = sqlx::query(
        "UPDATE watch_morning SET state = 'failed', cost_usd = $2, error = $3, \
                fingerprint = $4, \
                finished_at = now(), lease_until = NULL WHERE id = $1 AND state = 'claimed'",
    )
    .bind(id)
    .bind(cost.max(Decimal::ZERO))
    .bind(clip(error, 80))
    .bind(fingerprint.map(sqlx::types::Json))
    .execute(pool)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(state_err(pool, id).await);
    }
    Ok(())
}

pub async fn list(pool: &PgPool, limit: i64) -> Result<Vec<MorningBrief>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT id, day, created_at, state, output, cost_usd, model, error \
           FROM watch_morning ORDER BY id DESC LIMIT $1",
    )
    .bind(limit.clamp(1, 60))
    .fetch_all(pool)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(MorningBrief {
                id: r.try_get("id")?,
                day: r.try_get::<NaiveDate, _>("day")?.to_string(),
                created_at_ns: ts_ns(r.try_get("created_at")?),
                state: r.try_get("state")?,
                output: r
                    .try_get::<Option<Value>, _>("output")?
                    .and_then(|v| serde_json::from_value(v).ok()),
                cost_usd: r.try_get("cost_usd")?,
                model: r.try_get("model")?,
                error: r.try_get("error")?,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn the_brief_is_due_from_the_pacific_hour_once_a_day_with_retries() {
        // 2026-11-30 12:59 UTC is 04:59 PST; 13:00 UTC is 05:00.
        let at = |h, m| Utc.with_ymd_and_hms(2026, 11, 30, h, m, 0).unwrap();
        assert!(!due(at(12, 59), 5, false, 0, None));
        assert!(due(at(13, 0), 5, false, 0, None));
        assert!(!due(at(13, 0), 5, true, 1, None), "done for the day");
        assert!(
            !due(at(13, 5), 5, false, 1, Some(at(13, 0))),
            "too soon to retry"
        );
        assert!(due(at(13, 10), 5, false, 1, Some(at(13, 0))));
        assert!(
            !due(at(14, 0), 5, false, 3, Some(at(13, 20))),
            "out of attempts"
        );
        // 07:59 UTC on Dec 1 is still Nov 30 in Seattle.
        let late = Utc.with_ymd_and_hms(2026, 12, 1, 7, 59, 0).unwrap();
        assert_eq!(pt_day(late).to_string(), "2026-11-30");
    }

    #[test]
    fn lists_are_cut_and_blanks_dropped() {
        let o = MorningOutput {
            headline: "h".repeat(400),
            summary: "s".into(),
            risk_level: "elevated".into(),
            overnight: vec!["".into(); 3]
                .into_iter()
                .chain(vec!["a".to_string(); 9])
                .collect(),
            watch_today: vec![],
            risks: vec![],
        };
        let c = clip_output(&o);
        assert_eq!(c.headline.chars().count(), MORNING_HEADLINE_CHARS);
        assert_eq!(c.overnight.len(), MORNING_LIST_MAX);
    }
}
