//! A frontier model's take on a page (W3, operator 2026-12-03: "Review on
//! page alerts"). When the watch sends a page (a 4%+ down gap, a severe
//! move, major negative news), core-api freezes the page and a snapshot
//! around it, agent-runner's review worker writes a short take (what it
//! means for the index, what would confirm it, what would undo it), and
//! telegram-bot sends it after the page.
//!
//! A read, never a recommendation: nothing grades it, nothing acts on it,
//! and neither the sweep nor the rules read it. As in the sweep, no fund
//! price and no vendor headline reaches the model.
//!
//! One take a wave (2026-12-06): a page is taken up once it is
//! `settle_mins` old, with every other page from the `wave_mins` after it,
//! so a market-wide gap paging a dozen names is one take, not the day's
//! allowance; the pages a take covered are never taken up again. Each
//! stock's row carries its index weight.
//!
//! Limits: one review at a time; at most two attempts a page, five minutes
//! apart; pages older than `max_age_mins` are not taken up; `daily_max` a
//! New York day; its spend counts against the desk's daily cap and, within
//! it, against `daily_cap_usd`.

use chrono::{DateTime, Duration, Utc};
use contracts::run_fingerprint::RunFingerprint;
use contracts::watch::{
    clip, ReviewClaim, ReviewInput, ReviewOutput, ReviewReport, WatchBoard, WatchReview,
    REVIEW_ITEM_CHARS, REVIEW_LIST_MAX, REVIEW_TAKE_CHARS,
};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use sqlx::{PgPool, Row};

use super::db::{self, LOCK};
use super::sweep::{board_rows, earnings_section, flow_symbols, iso, ts_ns};

/// Attempts a page, and the wait between them.
pub const MAX_ATTEMPTS: i64 = 2;
pub const RETRY_MINS: i64 = 5;

#[derive(Debug, Clone)]
pub struct ReviewConfig {
    /// `WATCH_REVIEW_ENABLED` (false).
    pub enabled: bool,
    /// Reviews a New York day (`WATCH_REVIEW_DAILY_MAX`, 6).
    pub daily_max: i64,
    /// The reviews' own spend a day, within the desk's cap
    /// (`WATCH_REVIEW_DAILY_COST_CAP_USD`, $2).
    pub daily_cap_usd: Decimal,
    /// A page older than this is not taken up (`WATCH_REVIEW_MAX_AGE_MINS`,
    /// 60): a take an hour late is history.
    pub max_age_mins: i64,
    /// A page and every other page this many minutes after it are one take
    /// (`WATCH_REVIEW_WAVE_MINS`, 10).
    pub wave_mins: i64,
    /// A page waits this long before it is taken up, so the rest of its
    /// check's pages are in (`WATCH_REVIEW_SETTLE_MINS`, 2).
    pub settle_mins: i64,
    pub lease_secs: i64,
}

/// What a page must be to be taken up: a page that notifies, young enough,
/// settled, never a fund's, and covered by no done or running take.
const ELIGIBLE: &str = "e.severity = 'page' AND e.notify \
            AND e.observed_at > $1 AND NOT (e.symbol = ANY($2)) \
            AND e.created_at <= $5 \
            AND NOT EXISTS (SELECT 1 FROM watch_reviews r \
                             WHERE r.state IN ('done', 'claimed') \
                               AND (r.event_id = e.id OR e.id = ANY(r.wave_event_ids)))";

#[derive(Debug, thiserror::Error)]
pub enum ReviewError {
    #[error("not found")]
    NotFound,
    #[error("review is {0}, not claimed")]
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
    Work(Box<ReviewClaim>),
}

pub async fn claim(
    pool: &PgPool,
    cfg: &ReviewConfig,
    run_cap: Decimal,
    desk_cap: Decimal,
    day_start: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<Claim, ReviewError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(LOCK)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE watch_reviews SET state = 'failed', cost_usd = run_cap_usd, \
                error = 'lease_lapsed', finished_at = now() \
          WHERE state = 'claimed' AND lease_until < now()",
    )
    .execute(&mut *tx)
    .await?;
    let r = sqlx::query(
        "SELECT COUNT(*) FILTER (WHERE state = 'claimed') AS running, \
                COUNT(*) FILTER (WHERE created_at >= $1) AS today, \
                COALESCE(SUM(cost_usd) FILTER (WHERE finished_at >= $1 \
                         AND state IN ('done', 'failed')), 0) AS spent, \
                COALESCE(SUM(run_cap_usd) FILTER (WHERE state = 'claimed'), 0) AS reserved \
           FROM watch_reviews",
    )
    .bind(day_start)
    .fetch_one(&mut *tx)
    .await?;
    let running: i64 = r.try_get("running")?;
    let today: i64 = r.try_get("today")?;
    let own_spent: Decimal = r.try_get("spent")?;
    let own_reserved: Decimal = r.try_get("reserved")?;
    if running > 0 || today >= cfg.daily_max {
        tx.commit().await?;
        return Ok(Claim::NotDue);
    }
    let board: Option<Value> = sqlx::query_scalar("SELECT board FROM watch_board")
        .fetch_optional(&mut *tx)
        .await?;
    let board = board.and_then(|b| serde_json::from_value::<WatchBoard>(b).ok());
    let funds = flow_symbols(board.as_ref());
    // The oldest page not yet reviewed, young enough, with an attempt left
    // and no attempt in the last few minutes. Never a fund's own page.
    let page = sqlx::query(&format!(
        "SELECT e.id, e.kind, e.symbol, e.severity, e.title, e.detail, e.observed_at \
               FROM watch_events e \
              WHERE {ELIGIBLE} \
                AND (SELECT COUNT(*) FROM watch_reviews r WHERE r.event_id = e.id) < $3 \
                AND NOT EXISTS (SELECT 1 FROM watch_reviews r WHERE r.event_id = e.id \
                                 AND r.created_at > $4) \
              ORDER BY e.observed_at, e.id LIMIT 1"
    ))
    .bind(now - Duration::minutes(cfg.max_age_mins))
    .bind(&funds)
    .bind(MAX_ATTEMPTS)
    .bind(now - Duration::minutes(RETRY_MINS))
    .bind(now - Duration::minutes(cfg.settle_mins))
    .fetch_optional(&mut *tx)
    .await?;
    let Some(page) = page else {
        tx.commit().await?;
        return Ok(Claim::NotDue);
    };
    let (spent, reserved) = db::spend(&mut tx, day_start).await?;
    if spent + reserved + run_cap > desk_cap {
        tx.commit().await?;
        return Ok(Claim::BudgetExhausted {
            spent,
            reserved,
            cap: desk_cap,
        });
    }
    if own_spent + own_reserved + run_cap > cfg.daily_cap_usd {
        tx.commit().await?;
        return Ok(Claim::BudgetExhausted {
            spent: own_spent,
            reserved: own_reserved,
            cap: cfg.daily_cap_usd,
        });
    }
    let event_id: i64 = page.try_get("id")?;
    let event = page_json(&page)?;
    let first_at: DateTime<Utc> = page.try_get("observed_at")?;
    // The rest of the wave: every other eligible page from the
    // `wave_mins` after the first, oldest first, a dozen at most.
    let others = sqlx::query(&format!(
        "SELECT e.id, e.kind, e.symbol, e.severity, e.title, e.detail, e.observed_at \
           FROM watch_events e \
          WHERE {ELIGIBLE} AND e.id <> $3 \
            AND e.observed_at >= $4 AND e.observed_at <= $6 \
          ORDER BY e.observed_at, e.id LIMIT 12"
    ))
    .bind(now - Duration::minutes(cfg.max_age_mins))
    .bind(&funds)
    .bind(event_id)
    .bind(first_at)
    .bind(now - Duration::minutes(cfg.settle_mins))
    .bind(first_at + Duration::minutes(cfg.wave_mins))
    .fetch_all(&mut *tx)
    .await?;
    let mut wave_ids = vec![event_id];
    let mut wave = Vec::with_capacity(others.len());
    for p in &others {
        wave_ids.push(p.try_get("id")?);
        wave.push(page_json(p)?);
    }
    let input = build_input(&mut tx, event, wave, &wave_ids, board, &funds, now).await?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO watch_reviews (event_id, state, input, lease_until, run_cap_usd, \
                                    wave_event_ids) \
         VALUES ($1, 'claimed', $2, now() + make_interval(secs => $3), $4, $5) RETURNING id",
    )
    .bind(event_id)
    .bind(serde_json::to_value(&input).unwrap_or(Value::Null))
    .bind(cfg.lease_secs as f64)
    .bind(run_cap)
    .bind(&wave_ids)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Claim::Work(Box::new(ReviewClaim {
        id,
        event_id,
        input,
    })))
}

fn page_json(page: &sqlx::postgres::PgRow) -> Result<Value, sqlx::Error> {
    Ok(json!({
        "kind": page.try_get::<String, _>("kind")?,
        "symbol": page.try_get::<String, _>("symbol")?,
        "severity": page.try_get::<String, _>("severity")?,
        "title": page.try_get::<String, _>("title")?,
        "detail": page.try_get::<String, _>("detail")?,
        "at": iso(page.try_get("observed_at")?),
    }))
}

/// The board's rows as the sweep reads them, each stock's with its index
/// weight, percent (the take asks how heavy the name is; Friday's six said
/// the weight was not in the snapshot).
pub(crate) fn weighted_rows(board: &WatchBoard) -> Vec<Value> {
    board_rows(board)
        .into_iter()
        .map(|mut v| {
            let w = v["symbol"]
                .as_str()
                .and_then(|s| board.weights.get(s))
                .copied();
            if let Some(w) = w {
                v["index_weight_pct"] = json!(w);
            }
            v
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
async fn build_input(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    event: Value,
    wave: Vec<Value>,
    wave_ids: &[i64],
    board: Option<WatchBoard>,
    funds: &[String],
    now: DateTime<Utc>,
) -> Result<ReviewInput, sqlx::Error> {
    let since = now - Duration::hours(6);
    let scores: Option<Value> =
        sqlx::query_scalar("SELECT payload FROM watch_scores ORDER BY as_of DESC, id DESC LIMIT 1")
            .fetch_optional(&mut **tx)
            .await?;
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
    let board = board.map(|b| weighted_rows(&b)).unwrap_or_default();
    // The funds' events only for their volume, as in the sweep.
    let events = sqlx::query(
        "SELECT kind, symbol, severity, title, observed_at FROM watch_events \
          WHERE observed_at > $1 AND NOT (id = ANY($2)) \
            AND (kind = 'volume' OR NOT (symbol = ANY($3))) \
          ORDER BY id DESC LIMIT 30",
    )
    .bind(since)
    .bind(wave_ids)
    .bind(funds)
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
          ORDER BY (impact = 'major') DESC, published_at DESC LIMIT 20",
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
    Ok(ReviewInput {
        as_of_ns: ts_ns(now),
        event,
        wave,
        scores,
        board,
        events,
        news,
        earnings,
        market,
    })
}

fn clip_list(v: &[String]) -> Vec<String> {
    v.iter()
        .filter(|s| !s.trim().is_empty())
        .take(REVIEW_LIST_MAX)
        .map(|s| clip(s, REVIEW_ITEM_CHARS))
        .collect()
}

pub fn clip_output(o: &ReviewOutput) -> ReviewOutput {
    ReviewOutput {
        take: clip(&o.take, REVIEW_TAKE_CHARS),
        confirms: clip_list(&o.confirms),
        undoes: clip_list(&o.undoes),
    }
}

pub async fn report(pool: &PgPool, id: i64, rep: &ReviewReport) -> Result<(), ReviewError> {
    rep.output.check().map_err(ReviewError::Bad)?;
    let out = clip_output(&rep.output);
    let n = sqlx::query(
        "UPDATE watch_reviews SET state = 'done', output = $2, cost_usd = $3, model = $4, \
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

async fn state_err(pool: &PgPool, id: i64) -> ReviewError {
    match sqlx::query_scalar::<_, String>("SELECT state FROM watch_reviews WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await
    {
        Ok(None) => ReviewError::NotFound,
        Ok(Some(s)) => ReviewError::NotClaimed(s),
        Err(e) => ReviewError::Sql(e),
    }
}

pub async fn fail(
    pool: &PgPool,
    id: i64,
    cost: Decimal,
    error: &str,
    fingerprint: Option<&RunFingerprint>,
) -> Result<(), ReviewError> {
    let n = sqlx::query(
        "UPDATE watch_reviews SET state = 'failed', cost_usd = $2, error = $3, \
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

/// Finished reviews, oldest first after `after_id`, or the newest `limit`
/// when `after_id` is `None` (in id order either way).
pub async fn list_done(
    pool: &PgPool,
    after_id: Option<i64>,
    limit: i64,
) -> Result<Vec<WatchReview>, sqlx::Error> {
    let limit = limit.clamp(1, 50);
    let rows = match after_id {
        Some(after) => {
            sqlx::query(
                "SELECT r.id, r.event_id, e.symbol, e.title, r.created_at, r.output, \
                        r.cost_usd, r.model, \
                        ARRAY(SELECT w.symbol FROM unnest(r.wave_event_ids) WITH ORDINALITY u(id, n) \
                                JOIN watch_events w ON w.id = u.id ORDER BY u.n) AS wave_symbols \
                   FROM watch_reviews r JOIN watch_events e ON e.id = r.event_id \
                  WHERE r.state = 'done' AND r.id > $1 ORDER BY r.id LIMIT $2",
            )
            .bind(after)
            .bind(limit)
            .fetch_all(pool)
            .await?
        }
        None => {
            let mut v = sqlx::query(
                "SELECT r.id, r.event_id, e.symbol, e.title, r.created_at, r.output, \
                        r.cost_usd, r.model, \
                        ARRAY(SELECT w.symbol FROM unnest(r.wave_event_ids) WITH ORDINALITY u(id, n) \
                                JOIN watch_events w ON w.id = u.id ORDER BY u.n) AS wave_symbols \
                   FROM watch_reviews r JOIN watch_events e ON e.id = r.event_id \
                  WHERE r.state = 'done' ORDER BY r.id DESC LIMIT $1",
            )
            .bind(limit)
            .fetch_all(pool)
            .await?;
            v.reverse();
            v
        }
    };
    rows.iter()
        .filter_map(|r| {
            let output: ReviewOutput =
                serde_json::from_value(r.try_get::<Value, _>("output").ok()?).ok()?;
            Some(Ok(WatchReview {
                id: r.try_get("id").ok()?,
                event_id: r.try_get("event_id").ok()?,
                symbol: r.try_get("symbol").ok()?,
                event_title: r.try_get("title").ok()?,
                wave_symbols: r.try_get("wave_symbols").ok()?,
                created_at_ns: ts_ns(r.try_get("created_at").ok()?),
                output,
                cost_usd: r.try_get("cost_usd").ok()?,
                model: r.try_get("model").ok()?,
            }))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_stock_row_carries_its_index_weight() {
        let row = |s: &str, role: &str| -> contracts::watch::BoardRow {
            serde_json::from_value(json!({
                "symbol": s, "role": role, "last": null, "last_trade_ns": null,
                "prev_close": null, "change_pct": null, "change_5d_pct": null,
                "change_20d_pct": null, "atr14": null, "atr_pct": null,
                "rel_volume": null, "closes": []
            }))
            .unwrap()
        };
        let board = WatchBoard {
            as_of_ns: 0,
            session_phase: None,
            move_window_mins: 30,
            rows: vec![row("INDEX", "composite"), row("NVDA", "constituent")],
            weights: [("NVDA".to_string(), Decimal::new(821, 2))]
                .into_iter()
                .collect(),
            trend: Vec::new(),
            market: None,
        };
        let rows = weighted_rows(&board);
        assert_eq!(rows[1]["index_weight_pct"], json!(Decimal::new(821, 2)));
        assert!(
            rows[0].get("index_weight_pct").is_none(),
            "the composite has none"
        );
    }

    #[test]
    fn output_is_cut_and_blank_items_dropped() {
        let o = ReviewOutput {
            take: "t".repeat(900),
            confirms: vec!["".into(), "a".into(), "b".into(), "c".into(), "d".into()],
            undoes: vec!["x".repeat(400)],
        };
        let c = clip_output(&o);
        assert_eq!(c.take.chars().count(), REVIEW_TAKE_CHARS);
        assert_eq!(c.confirms, vec!["a", "b", "c"]);
        assert_eq!(c.undoes[0].chars().count(), REVIEW_ITEM_CHARS);
        assert!(ReviewOutput {
            take: " ".into(),
            confirms: vec![],
            undoes: vec![]
        }
        .check()
        .is_err());
    }
}
