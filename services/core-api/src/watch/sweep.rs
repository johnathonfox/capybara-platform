//! The 30-minute sweep (DECISIONS 42/43/45): core-api decides when one is
//! due and on which tier, freezes what it will read, holds its cost inside
//! the desk's daily cap, and turns its answer into a recommendation when
//! the answer changes. agent-runner only runs the model.
//!
//! A sweep is due every `interval` minutes, or sooner (but not within
//! `min_gap` of the last) when something woke it: a notifying event, or a
//! news item triage labelled major or negative. A page, or such news,
//! runs it on the frontier tier; anything else on the cheap one.
//!
//! What the model reads is built here from core-api's own store: the latest
//! scores, the board without its closes or the funds' rows, the funds'
//! flows (relative volume, off-exchange short-sale share; no price), the last six hours' events (titles
//! only: a news event's detail carries a vendor headline), and the last
//! twelve hours' triaged news as labels and triage's own one-line notes,
//! never a headline. Untrusted vendor text never reaches it.

use chrono::{DateTime, Duration, Utc};
use contracts::run_fingerprint::RunFingerprint;
use contracts::watch::{
    self as w, clip, NewRecommendation, Sweep, SweepClaim, SweepInput, SweepOutput, SweepReport,
    WatchBoard,
};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use sqlx::{PgPool, Row};

use super::db::{self, LOCK};
use super::desk;

pub const CHEAP: &str = "cheap";
/// The sweep source's definition (the pre-registration's versions): 3 reads
/// the constituents and the funds' flows, never a fund's price; 4 adds the
/// stocks' off-exchange short-sale share; 5 adds their earnings; 6 the
/// market calendar (but this constant was left at 5: rows labelled 5 from
/// that deploy, 2026-12-01 17:45 UTC, ran version 6); 7 the gap alerts in
/// percent, both directions, every 15 minutes outside regular hours with
/// the overnight session, and earnings results among the events; 8 the
/// rules' risk score's new input, the weight reporting by the next session
/// (W10), among the scores it reads; 9 the board's change named
/// `since_last_close_pct` instead of `day_pct` while the market is closed
/// before a session (weekends, holidays, before 04:00 ET), and no
/// recommendation from a sweep while the market is closed (2026-12-06); 10
/// the frontier tier on Claude Opus 5.6 (2026-12-22).
pub const VERSION: i32 = 10;
pub const FRONTIER: &str = "frontier";

#[derive(Debug, Clone)]
pub struct SweepConfig {
    pub enabled: bool,
    pub interval_mins: i64,
    pub min_gap_mins: i64,
    pub lease_secs: i64,
    /// The sweep's own share of the desk's daily cap
    /// (`WATCH_SWEEP_DAILY_COST_CAP_USD`, $5): a run of pages waking
    /// frontier sweeps can never starve triage.
    pub daily_cap_usd: Decimal,
}

#[derive(Debug, thiserror::Error)]
pub enum SweepError {
    #[error("not found")]
    NotFound,
    #[error("sweep is {0}, not claimed")]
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
    Work(Box<SweepClaim>),
}

pub(crate) fn ts_ns(t: DateTime<Utc>) -> i64 {
    t.timestamp_nanos_opt().unwrap_or(i64::MAX)
}

/// Why a sweep is due, and on which tier; `None` when it is not.
pub fn due(
    last: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    pages: i64,
    warns: i64,
    hot_news: i64,
    cfg: &SweepConfig,
) -> Option<(String, &'static str)> {
    let tier = if pages > 0 || hot_news > 0 {
        FRONTIER
    } else {
        CHEAP
    };
    let Some(last) = last else {
        return Some(("first sweep".into(), tier));
    };
    let elapsed = (now - last).num_minutes();
    let woke = pages + warns + hot_news > 0;
    if woke && elapsed >= cfg.min_gap_mins {
        let mut why = Vec::new();
        if pages > 0 {
            why.push(format!("{pages} page(s)"));
        }
        if warns > 0 {
            why.push(format!("{warns} warning(s)"));
        }
        if hot_news > 0 {
            why.push(format!(
                "{hot_news} news item(s) labelled major or negative"
            ));
        }
        return Some((format!("woken: {}", why.join(", ")), tier));
    }
    (elapsed >= cfg.interval_mins).then(|| ("schedule".to_string(), tier))
}

/// The names read for their flows only: the fund and the inverse funds
/// (SOXL alone when the board has none).
pub(crate) fn flow_symbols(board: Option<&WatchBoard>) -> Vec<String> {
    let v: Vec<String> = board
        .map(|b| {
            b.rows
                .iter()
                .filter(|r| r.role == "fund" || r.role == "inverse")
                .map(|r| r.symbol.clone())
                .collect()
        })
        .unwrap_or_default();
    if v.is_empty() {
        vec!["SOXL".to_string()]
    } else {
        v
    }
}

/// The funds' flows as a model reads them: relative volume now, and the
/// latest off-exchange short-sale share against its own average over the
/// sessions before it. No price, no change, no ATR.
pub(crate) async fn flows(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    board: Option<&WatchBoard>,
) -> Result<Vec<Value>, sqlx::Error> {
    let Some(board) = board else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for r in board
        .rows
        .iter()
        .filter(|r| r.role == "fund" || r.role == "inverse")
    {
        let days = sqlx::query(
            "SELECT day, short_volume, total_volume FROM watch_short_volume \
              WHERE symbol = $1 AND total_volume > 0 ORDER BY day DESC LIMIT 21",
        )
        .bind(&r.symbol)
        .fetch_all(&mut **tx)
        .await?;
        let share = |row: &sqlx::postgres::PgRow| -> Result<Decimal, sqlx::Error> {
            let s: i64 = row.try_get("short_volume")?;
            let t: i64 = row.try_get("total_volume")?;
            Ok(Decimal::from(s) * Decimal::from(100) / Decimal::from(t))
        };
        let short = match days.split_first() {
            None => Value::Null,
            Some((latest, before)) => {
                let prior: Vec<Decimal> = before.iter().map(share).collect::<Result<_, _>>()?;
                let avg = (!prior.is_empty()).then(|| {
                    (prior.iter().copied().sum::<Decimal>() / Decimal::from(prior.len()))
                        .round_dp(1)
                });
                json!({
                    "day": latest.try_get::<chrono::NaiveDate, _>("day")?.to_string(),
                    "off_exchange_short_share_pct": share(latest)?.round_dp(1),
                    "average_prior_sessions_pct": avg,
                    "prior_sessions": prior.len(),
                })
            }
        };
        out.push(json!({
            "symbol": r.symbol,
            "role": if r.role == "inverse" { "inverse fund (bets the index falls)" } else { "3x fund (bets the index rises)" },
            "rel_volume": r.rel_volume,
            "short_sales": short,
        }));
    }
    if let Some(stocks) = stock_shorts(tx, board).await? {
        out.push(stocks);
    }
    Ok(out)
}

/// The constituents' earnings as a model reads them: those reporting in the
/// next `ahead` days with their index weight and the estimates, the weight
/// reporting in the next week, and those reported in the last `back` days
/// with how far the actuals landed from the estimates. Only names in the
/// index weights. `None` when nothing is held for the window.
pub async fn earnings_section(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    board: &WatchBoard,
    today: chrono::NaiveDate,
) -> Result<Option<Value>, sqlx::Error> {
    const AHEAD: i64 = 10;
    const BACK: i64 = 5;
    let rows = db::list_earnings(
        &mut **tx,
        today - Duration::days(BACK),
        today + Duration::days(AHEAD),
    )
    .await?;
    let weight = |s: &str| board.weights.get(s).copied();
    let surprise = |actual: Option<Decimal>, est: Option<Decimal>| match (actual, est) {
        (Some(a), Some(e)) if !e.is_zero() => {
            Some(((a - e) * Decimal::from(100) / e.abs()).round_dp(1))
        }
        _ => None,
    };
    let (mut upcoming, mut reported) = (Vec::new(), Vec::new());
    let mut weight_next_week = Decimal::ZERO;
    for r in rows.iter() {
        let Some(w) = weight(&r.symbol) else { continue };
        let Ok(date) = chrono::NaiveDate::parse_from_str(&r.date, "%Y-%m-%d") else {
            continue;
        };
        let days = (date - today).num_days();
        let out = r.eps_actual.is_some() || r.revenue_actual.is_some();
        if date >= today && !out {
            if days <= 7 {
                weight_next_week += w;
            }
            upcoming.push(json!({
                "symbol": r.symbol, "weight_pct": w, "date": r.date, "time": r.time,
                "days_away": days,
                "eps_estimate": r.eps_estimate, "revenue_estimate": r.revenue_estimate,
            }));
        } else if out {
            reported.push(json!({
                "symbol": r.symbol, "weight_pct": w, "date": r.date, "time": r.time,
                "eps_actual": r.eps_actual, "eps_estimate": r.eps_estimate,
                "eps_surprise_pct": surprise(r.eps_actual, r.eps_estimate),
                "revenue_surprise_pct": surprise(r.revenue_actual, r.revenue_estimate),
            }));
        }
    }
    if upcoming.is_empty() && reported.is_empty() {
        return Ok(None);
    }
    Ok(Some(json!({
        "today": today.to_string(),
        "upcoming_next_10_days": upcoming,
        "index_weight_reporting_next_7_days_pct": weight_next_week,
        "reported_last_5_days": reported,
    })))
}

/// How many of the heaviest names are listed by their change, each way.
const STOCK_SHORT_NAMES: usize = 3;

/// The index's stocks' off-exchange short-sale share (operator 2026-11-30,
/// "a"): each stock's latest share and its own average over the sessions
/// before, weighted by the index weights, and the heaviest ten names whose
/// share rose and fell most against their own average. Only names with data
/// on the latest day count, and the weight they cover is given.
pub async fn stock_shorts(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    board: &WatchBoard,
) -> Result<Option<Value>, sqlx::Error> {
    if board.weights.is_empty() {
        return Ok(None);
    }
    let symbols: Vec<String> = board.weights.keys().cloned().collect();
    let rows = sqlx::query(
        "SELECT symbol, day, short_volume, total_volume FROM ( \
           SELECT symbol, day, short_volume, total_volume, \
                  row_number() OVER (PARTITION BY symbol ORDER BY day DESC) AS rn \
             FROM watch_short_volume WHERE symbol = ANY($1) AND total_volume > 0) t \
          WHERE rn <= 21 ORDER BY symbol, day DESC",
    )
    .bind(&symbols)
    .fetch_all(&mut **tx)
    .await?;
    let mut by: std::collections::BTreeMap<String, Vec<(chrono::NaiveDate, Decimal)>> =
        Default::default();
    for r in &rows {
        let s: i64 = r.try_get("short_volume")?;
        let t: i64 = r.try_get("total_volume")?;
        by.entry(r.try_get("symbol")?).or_default().push((
            r.try_get("day")?,
            Decimal::from(s) * Decimal::from(100) / Decimal::from(t),
        ));
    }
    let Some(latest_day) = by.values().filter_map(|v| v.first().map(|(d, _)| *d)).max() else {
        return Ok(None);
    };
    // (symbol, weight, latest share, prior average)
    let mut names: Vec<(String, Decimal, Decimal, Decimal)> = Vec::new();
    for (sym, days) in &by {
        let Some(w) = board
            .weights
            .get(sym)
            .copied()
            .filter(|w| *w > Decimal::ZERO)
        else {
            continue;
        };
        let Some(((day, latest), prior)) = days.split_first().map(|(f, r)| (*f, r)) else {
            continue;
        };
        if day != latest_day || prior.is_empty() {
            continue;
        }
        let avg = prior.iter().map(|(_, v)| *v).sum::<Decimal>() / Decimal::from(prior.len());
        names.push((sym.clone(), w, latest, avg));
    }
    let covered: Decimal = names.iter().map(|n| n.1).sum();
    let total: Decimal = board.weights.values().copied().sum();
    if covered.is_zero() || total.is_zero() {
        return Ok(None);
    }
    let weighted = |f: fn(&(String, Decimal, Decimal, Decimal)) -> Decimal| {
        (names.iter().map(|n| n.1 * f(n)).sum::<Decimal>() / covered).round_dp(1)
    };
    let mut heavy = names.clone();
    heavy.sort_by_key(|n| std::cmp::Reverse(n.1));
    heavy.truncate(10);
    heavy.sort_by_key(|n| std::cmp::Reverse(n.2 - n.3));
    let line = |n: &(String, Decimal, Decimal, Decimal)| {
        json!({
            "symbol": n.0,
            "weight_pct": n.1,
            "share_pct": n.2.round_dp(1),
            "own_average_pct": n.3.round_dp(1),
        })
    };
    Ok(Some(json!({
        "symbol": "INDEX STOCKS",
        "role": "the index's stocks at their weights",
        "short_sales": {
            "day": latest_day.to_string(),
            "off_exchange_short_share_pct": weighted(|n| n.2),
            "average_prior_sessions_pct": weighted(|n| n.3),
            "weight_covered_pct": (covered * Decimal::from(100) / total).round_dp(0),
            "heavy_names_rising_most": heavy.iter().take(STOCK_SHORT_NAMES).filter(|n| n.2 > n.3).map(line).collect::<Vec<_>>(),
            "heavy_names_falling_most": heavy.iter().rev().take(STOCK_SHORT_NAMES).filter(|n| n.2 < n.3).map(line).collect::<Vec<_>>(),
        },
    })))
}

/// The fund's symbol on the board (SOXL when the board has none).
pub(crate) fn fund_symbol(board: Option<&WatchBoard>) -> String {
    board
        .and_then(|b| b.rows.iter().find(|r| r.role == "fund"))
        .map(|r| r.symbol.clone())
        .unwrap_or_else(|| "SOXL".to_string())
}

/// Whether the board's change figure is a move since the last regular close
/// rather than a session's change: the market closed and today's session
/// not begun (a weekend or a holiday, or a weekday before 04:00 ET). Then
/// the figure is mostly after-hours trading against the last close, and
/// the model is told so by its name (operator 2026-12-06: a Sunday sweep
/// read Friday's after-hours -1.95% as the session's drop, which was about
/// -8%).
pub(crate) fn since_last_close(board: &WatchBoard) -> bool {
    if board.session_phase.as_deref() != Some("closed") {
        return false;
    }
    let Some(m) = board.market.as_ref() else {
        return false;
    };
    let Some(day) = m.today_session.as_ref() else {
        return true;
    };
    let et = DateTime::<Utc>::from_timestamp_nanos(board.as_of_ns)
        .with_timezone(&chrono_tz::America::New_York)
        .format("%H:%M")
        .to_string();
    day.date == m.today && et.as_str() < day.open.as_str()
}

/// Whether today has no session at all (a weekend or a holiday, by the
/// broker's calendar) and the market is closed: a sweep then still runs and
/// shows on `/watch`, but its answer is never a recommendation (operator
/// 2026-12-06: the sweep sent "stay flat" and "no new entries" by turns
/// every two to three hours over a weekend, when nothing could be done).
/// An unread calendar never suppresses.
pub(crate) fn no_session_today(board: &WatchBoard) -> bool {
    board.session_phase.as_deref() == Some("closed")
        && board
            .market
            .as_ref()
            .is_some_and(|m| m.today_session.is_none())
}

/// The board as the model reads it: the composite and the constituents, no
/// closes. The funds' rows are left out: every read comes from the index's
/// stocks, never a fund's price (operator 2026-11-30); their flows come
/// separately, without price ([`flows`]).
pub(crate) fn board_rows(board: &WatchBoard) -> Vec<Value> {
    let key = if since_last_close(board) {
        "since_last_close_pct"
    } else {
        "day_pct"
    };
    board
        .rows
        .iter()
        // Constituents and the composite only: never a fund's price, nor a
        // market marker (QQQ, SMH: shown on the board for the operator alone).
        .filter(|r| r.role == "constituent" || r.role == "composite")
        .map(|r| {
            let mut v = json!({
                "symbol": r.symbol,
                "role": r.role,
                "5d_pct": r.change_5d_pct,
                "20d_pct": r.change_20d_pct,
                "window_move_atr": r.move_window_atr,
                "atr_pct": r.atr_pct,
                "rel_volume": r.rel_volume,
            });
            v[key] = json!(r.change_pct);
            v
        })
        .collect()
}

pub(crate) fn iso(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%d %H:%M UTC").to_string()
}

/// Settle what time has decided: a claimed sweep whose lease passed fails at
/// its cap.
async fn settle(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE watch_sweeps SET state = 'failed', cost_usd = run_cap_usd, \
                error = 'lease_lapsed', finished_at = now() \
          WHERE state = 'claimed' AND lease_until < now()",
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn claim(
    pool: &PgPool,
    cfg: &SweepConfig,
    cheap_cap: Decimal,
    frontier_cap: Decimal,
    daily_cap: Decimal,
    day_start: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<Claim, SweepError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(LOCK)
        .execute(&mut *tx)
        .await?;
    settle(&mut tx).await?;
    let last: Option<DateTime<Utc>> =
        sqlx::query_scalar("SELECT MAX(created_at) FROM watch_sweeps")
            .fetch_one(&mut *tx)
            .await?;
    let since = last.unwrap_or(now - Duration::hours(6));
    let r = sqlx::query(
        "SELECT COUNT(*) FILTER (WHERE severity = 'page') AS pages, \
                COUNT(*) FILTER (WHERE severity = 'warn') AS warns \
           FROM watch_events WHERE notify AND created_at > $1",
    )
    .bind(since)
    .fetch_one(&mut *tx)
    .await?;
    let (pages, warns): (i64, i64) = (r.try_get("pages")?, r.try_get("warns")?);
    let hot_news: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM watch_news WHERE triage_state = 'done' AND triaged_at > $1 \
            AND (impact = 'major' OR sentiment = 'negative')",
    )
    .bind(since)
    .fetch_one(&mut *tx)
    .await?;
    let Some((wake, tier)) = due(last, now, pages, warns, hot_news, cfg) else {
        tx.commit().await?;
        return Ok(Claim::NotDue);
    };
    let cap = if tier == FRONTIER {
        frontier_cap
    } else {
        cheap_cap
    };
    let (spent, reserved) = db::spend(&mut tx, day_start).await?;
    if spent + reserved + cap > daily_cap {
        tx.commit().await?;
        return Ok(Claim::BudgetExhausted {
            spent,
            reserved,
            cap: daily_cap,
        });
    }
    let r = sqlx::query(
        "SELECT COALESCE(SUM(cost_usd) FILTER (WHERE finished_at >= $1 \
                AND state IN ('done', 'failed')), 0) AS spent, \
                COALESCE(SUM(run_cap_usd) FILTER (WHERE state = 'claimed'), 0) AS reserved \
           FROM watch_sweeps",
    )
    .bind(day_start)
    .fetch_one(&mut *tx)
    .await?;
    let (s_spent, s_reserved): (Decimal, Decimal) = (r.try_get("spent")?, r.try_get("reserved")?);
    if s_spent + s_reserved + cap > cfg.daily_cap_usd {
        tx.commit().await?;
        return Ok(Claim::BudgetExhausted {
            spent: s_spent,
            reserved: s_reserved,
            cap: cfg.daily_cap_usd,
        });
    }

    let input = build_input(&mut tx, &wake, now).await?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO watch_sweeps (state, tier, wake, input, lease_until, run_cap_usd, version) \
         VALUES ('claimed', $1, $2, $3, now() + make_interval(secs => $4), $5, $6) RETURNING id",
    )
    .bind(tier)
    .bind(&wake)
    .bind(serde_json::to_value(&input).unwrap_or(Value::Null))
    .bind(cfg.lease_secs as f64)
    .bind(cap)
    .bind(VERSION)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Claim::Work(Box::new(SweepClaim {
        id,
        tier: tier.into(),
        input,
    })))
}

async fn build_input(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    wake: &str,
    now: DateTime<Utc>,
) -> Result<SweepInput, sqlx::Error> {
    let scores: Option<Value> =
        sqlx::query_scalar("SELECT payload FROM watch_scores ORDER BY as_of DESC, id DESC LIMIT 1")
            .fetch_optional(&mut **tx)
            .await?;
    let board: Option<Value> = sqlx::query_scalar("SELECT board FROM watch_board")
        .fetch_optional(&mut **tx)
        .await?;
    let board = board.and_then(|b| serde_json::from_value::<WatchBoard>(b).ok());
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
    let board = board.map(|b| board_rows(&b)).unwrap_or_default();
    // The funds' events only for their volume: their price is never read.
    let events = sqlx::query(
        "SELECT kind, symbol, severity, title, observed_at FROM watch_events \
          WHERE observed_at > $1 AND (kind = 'volume' OR NOT (symbol = ANY($2))) \
          ORDER BY id DESC LIMIT 40",
    )
    .bind(now - Duration::hours(6))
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
          WHERE triage_state = 'done' AND published_at > $1 \
          ORDER BY published_at DESC LIMIT 30",
    )
    .bind(now - Duration::hours(12))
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
    let previous: Option<Value> = sqlx::query_scalar(
        "SELECT output FROM watch_sweeps WHERE state = 'done' ORDER BY id DESC LIMIT 1",
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(SweepInput {
        as_of_ns: ts_ns(now),
        wake: wake.to_string(),
        scores,
        board,
        events,
        news,
        previous: previous.and_then(|v| serde_json::from_value(v).ok()),
        flows,
        earnings,
        market,
    })
}

fn clip_output(o: &SweepOutput) -> SweepOutput {
    let list = |v: &[String]| -> Vec<String> {
        v.iter()
            .filter(|s| !s.trim().is_empty())
            .take(8)
            .map(|s| clip(s, 240))
            .collect()
    };
    SweepOutput {
        thesis: clip(&o.thesis, w::SWEEP_THESIS_CHARS),
        evidence_for: list(&o.evidence_for),
        evidence_against: list(&o.evidence_against),
        invalidation: list(&o.invalidation),
        ..o.clone()
    }
}

/// The recommendation a changed sweep answer becomes, priced from the board
/// (the constituents at their weights, SOXL for reference). `None` without
/// a SOXL price.
pub fn recommendation(
    id: i64,
    o: &SweepOutput,
    board: Option<&WatchBoard>,
    model: Option<&str>,
    version: i32,
    now: DateTime<Utc>,
) -> Option<NewRecommendation> {
    let board = board?;
    let soxl = board.rows.iter().find(|r| r.role == "fund")?.last?;
    let prices: std::collections::BTreeMap<String, Decimal> = board
        .rows
        .iter()
        .filter(|r| r.role == "constituent")
        .filter_map(|r| r.last.map(|p| (r.symbol.clone(), p)))
        .collect();
    let weights = board
        .weights
        .iter()
        .filter(|(k, _)| prices.contains_key(*k))
        .map(|(k, v)| (k.clone(), *v))
        .collect();
    Some(NewRecommendation {
        dedupe_key: format!("sweep:{id}"),
        source: w::source::SWEEP.into(),
        action: o.action.clone(),
        horizon: o.horizon.clone(),
        why: format!("Risk {}. {}", o.risk_level.to_uppercase(), o.thesis),
        evidence_for: o.evidence_for.clone(),
        evidence_against: o.evidence_against.clone(),
        invalidation: o.invalidation.clone(),
        issued_at_ns: ts_ns(now),
        expires_at_ns: Some(ts_ns(now + Duration::minutes(o.expires_in_mins))),
        soxl_price: soxl,
        scores: None,
        model: model.map(str::to_string),
        constituent_prices: prices,
        constituent_weights: weights,
        version: Some(version),
    })
}

/// Record a claimed sweep's answer; when its action differs from the last
/// done sweep's, it becomes a recommendation, except on a day with no
/// session ([`no_session_today`]). Returns the recommendation's
/// id, if one was made.
pub async fn report(pool: &PgPool, id: i64, rep: &SweepReport) -> Result<Option<i64>, SweepError> {
    rep.output.check().map_err(SweepError::Bad)?;
    let out = clip_output(&rep.output);
    let mut tx = pool.begin().await?;
    // The version it was claimed under, not this build's: a deploy can land
    // between the two.
    let row: Option<(String, i32)> =
        sqlx::query_as("SELECT state, version FROM watch_sweeps WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    let version = match row {
        None => return Err(SweepError::NotFound),
        Some((state, version)) if state == "claimed" => version,
        Some((other, _)) => return Err(SweepError::NotClaimed(other)),
    };
    let previous: Option<String> = sqlx::query_scalar(
        "SELECT output->>'action' FROM watch_sweeps WHERE state = 'done' AND id < $1 \
          ORDER BY id DESC LIMIT 1",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .flatten();
    sqlx::query(
        "UPDATE watch_sweeps SET state = 'done', output = $2, cost_usd = $3, model = $4, \
                fingerprint = $5, \
                finished_at = now(), lease_until = NULL WHERE id = $1",
    )
    .bind(id)
    .bind(serde_json::to_value(&out).unwrap_or(Value::Null))
    .bind(rep.cost_usd.max(Decimal::ZERO))
    .bind(rep.model.as_deref().map(|m| clip(m, 80)))
    .bind(rep.fingerprint.as_ref().map(sqlx::types::Json))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    if previous.as_deref() == Some(out.action.as_str()) {
        return Ok(None);
    }
    let board = db::get_board(pool)
        .await?
        .and_then(|(b, _, _)| serde_json::from_value::<WatchBoard>(b).ok());
    if board.as_ref().is_some_and(no_session_today) {
        tracing::info!(
            sweep = id,
            action = %out.action,
            "sweep: action changed on a day with no session; shown, not recommended"
        );
        return Ok(None);
    }
    let Some(rec) = recommendation(
        id,
        &out,
        board.as_ref(),
        rep.model.as_deref(),
        version,
        Utc::now(),
    ) else {
        tracing::warn!(
            sweep = id,
            "sweep: action changed but the board has no SOXL price; no recommendation"
        );
        return Ok(None);
    };
    if let Err(why) = desk::check_recommendation(&rec) {
        tracing::warn!(sweep = id, %why, "sweep: recommendation refused");
        return Ok(None);
    }
    let rec_id = desk::insert_recommendation(pool, &rec).await?;
    if let Some(r) = rec_id {
        sqlx::query("UPDATE watch_sweeps SET recommendation_id = $2 WHERE id = $1")
            .bind(id)
            .bind(r)
            .execute(pool)
            .await?;
    }
    Ok(rec_id)
}

pub async fn fail(
    pool: &PgPool,
    id: i64,
    cost: Decimal,
    error: &str,
    fingerprint: Option<&RunFingerprint>,
) -> Result<(), SweepError> {
    let n = sqlx::query(
        "UPDATE watch_sweeps SET state = 'failed', cost_usd = $2, error = $3, \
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
        let s: Option<String> = sqlx::query_scalar("SELECT state FROM watch_sweeps WHERE id = $1")
            .bind(id)
            .fetch_optional(pool)
            .await?;
        return Err(match s {
            None => SweepError::NotFound,
            Some(s) => SweepError::NotClaimed(s),
        });
    }
    Ok(())
}

pub async fn list(pool: &PgPool, limit: i64) -> Result<Vec<Sweep>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT id, created_at, state, tier, wake, output, cost_usd, model, error, \
                recommendation_id FROM watch_sweeps ORDER BY id DESC LIMIT $1",
    )
    .bind(limit.clamp(1, 100))
    .fetch_all(pool)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(Sweep {
                id: r.try_get("id")?,
                created_at_ns: ts_ns(r.try_get("created_at")?),
                state: r.try_get("state")?,
                tier: r.try_get("tier")?,
                wake: r.try_get("wake")?,
                output: r
                    .try_get::<Option<Value>, _>("output")?
                    .and_then(|v| serde_json::from_value(v).ok()),
                cost_usd: r.try_get("cost_usd")?,
                model: r.try_get("model")?,
                error: r.try_get("error")?,
                recommendation_id: r.try_get("recommendation_id")?,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn cfg() -> SweepConfig {
        SweepConfig {
            enabled: true,
            interval_mins: 30,
            min_gap_mins: 5,
            lease_secs: 300,
            daily_cap_usd: Decimal::new(5, 0),
        }
    }

    /// The run fingerprint cannot see what core-api puts in the snapshot, so
    /// `VERSION` records it by hand, and by hand it was once missed: `market`
    /// was added with the constant left at 5. A new or renamed field fails
    /// here: bump `VERSION`, start a new record in the pre-registration, and
    /// update both sides below together.
    #[test]
    fn a_new_snapshot_field_needs_a_new_version() {
        let input = SweepInput {
            as_of_ns: 0,
            wake: String::new(),
            scores: None,
            board: vec![],
            events: vec![],
            news: vec![],
            previous: None,
            flows: vec![],
            earnings: None,
            market: None,
        };
        let v = serde_json::to_value(input).unwrap();
        let mut fields: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        fields.sort_unstable();
        assert_eq!(
            (VERSION, fields.join(" ").as_str()),
            (
                10,
                "as_of_ns board earnings events flows market news previous scores wake"
            )
        );
    }

    #[test]
    fn a_sweep_is_due_on_schedule_or_woken_and_the_tier_follows_the_wake() {
        let now = Utc.with_ymd_and_hms(2026, 11, 30, 18, 0, 0).unwrap();
        let ago = |m: i64| Some(now - Duration::minutes(m));
        assert_eq!(
            due(None, now, 0, 0, 0, &cfg()),
            Some(("first sweep".into(), CHEAP))
        );
        assert_eq!(due(ago(10), now, 0, 0, 0, &cfg()), None);
        assert_eq!(
            due(ago(30), now, 0, 0, 0, &cfg()),
            Some(("schedule".into(), CHEAP))
        );
        // A warning wakes it early on the cheap tier; a page or hot news on
        // the frontier one; never inside the minimum gap.
        assert_eq!(due(ago(6), now, 0, 1, 0, &cfg()).map(|d| d.1), Some(CHEAP));
        assert_eq!(
            due(ago(6), now, 1, 0, 0, &cfg()).map(|d| d.1),
            Some(FRONTIER)
        );
        let (why, tier) = due(ago(6), now, 0, 0, 2, &cfg()).unwrap();
        assert_eq!(tier, FRONTIER);
        assert_eq!(why, "woken: 2 news item(s) labelled major or negative");
        assert_eq!(due(ago(3), now, 1, 0, 0, &cfg()), None);
    }

    #[test]
    fn a_recommendation_is_priced_from_the_board_and_expires() {
        use contracts::watch::BoardRow;
        use rust_decimal_macros::dec;
        let row = |sym: &str, role: &str, last: Decimal| BoardRow {
            symbol: sym.into(),
            role: role.into(),
            last: Some(last),
            last_trade_ns: None,
            prev_close: None,
            change_pct: None,
            change_5d_pct: None,
            change_20d_pct: None,
            atr14: None,
            atr_pct: None,
            move_window_atr: None,
            move_5m_atr: None,
            move_15m_atr: None,
            last_source: None,
            rel_volume: None,
            closes: vec![],
        };
        let board = WatchBoard {
            as_of_ns: 0,
            session_phase: None,
            move_window_mins: 30,
            rows: vec![
                row("INDEX", "composite", dec!(82)),
                row("SOXL", "fund", dec!(40.5)),
                row("NVDA", "constituent", dec!(150)),
            ],
            weights: [
                ("NVDA".to_string(), dec!(8.21)),
                ("AMD".to_string(), dec!(9.22)),
            ]
            .into_iter()
            .collect(),
            trend: Vec::new(),
            market: None,
        };
        let o = SweepOutput {
            risk_level: "elevated".into(),
            action: "no_new_entries".into(),
            horizon: "1-5d".into(),
            thesis: "Export news.".into(),
            evidence_for: vec![],
            evidence_against: vec![],
            invalidation: vec![],
            expires_in_mins: 60,
        };
        let now = Utc.with_ymd_and_hms(2026, 11, 30, 18, 0, 0).unwrap();
        let r = recommendation(7, &o, Some(&board), Some("claude-opus-5-5"), 9, now).unwrap();
        assert_eq!(r.dedupe_key, "sweep:7");
        assert_eq!(r.source, "sweep");
        assert_eq!(r.soxl_price, dec!(40.5));
        assert_eq!(r.why, "Risk ELEVATED. Export news.");
        assert_eq!(r.constituent_prices.len(), 1);
        assert_eq!(
            r.constituent_weights.keys().collect::<Vec<_>>(),
            vec!["NVDA"],
            "weights of priced names only"
        );
        assert_eq!(r.expires_at_ns, Some(ts_ns(now + Duration::minutes(60))));
        assert!(recommendation(7, &o, None, None, 9, now).is_none());
        let rows = board_rows(&board);
        assert_eq!(rows.len(), 2, "the fund's row is left out");
        assert!(rows.iter().all(|r| r["symbol"] != "SOXL"));
    }

    #[test]
    fn the_snapshot_takes_the_index_and_its_stocks_never_a_fund_or_a_marker() {
        let row = |s: &str, role: &str| -> contracts::watch::BoardRow {
            serde_json::from_value(serde_json::json!({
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
            rows: vec![
                row("INDEX", "composite"),
                row("SOXL", "fund"),
                row("SOXS", "inverse"),
                row("QQQ", "market"),
                row("SMH", "market"),
                row("NVDA", "constituent"),
            ],
            weights: Default::default(),
            trend: Vec::new(),
            market: None,
        };
        let syms: Vec<String> = board_rows(&board)
            .iter()
            .map(|v| v["symbol"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(syms, vec!["INDEX", "NVDA"]);
    }

    #[test]
    fn a_closed_day_names_the_change_since_the_close_and_makes_no_recommendation() {
        use contracts::watch::{MarketDay, WatchMarket};
        let board_at = |utc: &str, phase: &str, today: &str, session: bool| WatchBoard {
            as_of_ns: ts_ns(utc.parse::<DateTime<Utc>>().unwrap()),
            session_phase: Some(phase.into()),
            move_window_mins: 30,
            rows: vec![],
            weights: Default::default(),
            trend: Vec::new(),
            market: Some(WatchMarket {
                today: today.into(),
                today_session: session.then(|| MarketDay {
                    date: today.into(),
                    open: "09:30".into(),
                    close: "16:00".into(),
                }),
                next_session: None,
            }),
        };
        // Sunday afternoon: no session today.
        let sun = board_at("2026-12-06T22:00:00Z", "closed", "2026-12-06", false);
        assert!(since_last_close(&sun));
        assert!(no_session_today(&sun));
        // Monday 03:00 ET, before pre-market: a move since Friday's close,
        // but Monday has a session, so a changed answer is recommended.
        let mon_early = board_at("2026-12-07T08:00:00Z", "closed", "2026-12-07", true);
        assert!(since_last_close(&mon_early));
        assert!(!no_session_today(&mon_early));
        // Monday 22:00 ET, after the close: the session's change.
        let mon_night = board_at("2026-12-08T03:00:00Z", "closed", "2026-12-07", true);
        assert!(!since_last_close(&mon_night));
        // Pre-market and regular hours are never "since the close".
        let pre = board_at("2026-12-07T12:00:00Z", "pre_market", "2026-12-07", true);
        assert!(!since_last_close(&pre) && !no_session_today(&pre));
        // An unread calendar never suppresses or renames.
        let mut unread = sun.clone();
        unread.market = None;
        assert!(!since_last_close(&unread) && !no_session_today(&unread));
    }
}
