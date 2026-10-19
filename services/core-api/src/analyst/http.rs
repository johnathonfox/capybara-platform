//! The analyst's routes (DECISIONS 24). One sub-router per guard, merged:
//! axum's `.layer()` covers only the routes registered before it (the
//! `ideas::router` pattern).
//!
//! - **Human**: `GET /levels-asks/{id}`, an ask as the ticket reads it. The
//!   ask itself is made by [`create`], mounted beside `GET /market/levels`
//!   in the submission arm because it reads the same daily bars.
//! - **Service** (agent-runner's levels worker): claim, result, fail. The
//!   service never asks; a human never answers.

use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use chrono::Utc;
use contracts::idea::Direction;
use contracts::levels_ask::{
    clip_rationale, AnalystAskView, AnalystBar, AnalystCheck, AnalystContext, AnalystProposal,
    AnalystRun, NewAnalystAsk,
};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::json;

use super::db::{self, AskDbError, AskRow, Claim, CreateRefused};
use super::AnalystConfig;
use crate::auth::session::AuthedUser;
use crate::ideas::{guard, state::et_day_start};
use crate::submit::levels::{compute, LevelsState};
use crate::submit::SubmitState;

#[derive(Clone)]
pub struct AnalystState {
    pub pool: sqlx::PgPool,
    pub cfg: Arc<AnalystConfig>,
}

pub fn router(st: AnalystState) -> Router {
    let human = Router::new()
        .route("/levels-asks/{id}", get(get_one))
        .layer(axum::middleware::from_fn(guard::require_human))
        .with_state(st.clone());
    let service = Router::new()
        .route("/levels-asks/claim", post(claim))
        .route("/levels-asks/{id}/result", post(result))
        .route("/levels-asks/{id}/fail", post(fail))
        .layer(axum::middleware::from_fn(guard::require_service))
        .with_state(st);
    human.merge(service)
}

fn err(code: StatusCode, error: &str, message: impl Into<String>) -> Response {
    (
        code,
        Json(json!({ "error": error, "message": message.into() })),
    )
        .into_response()
}

fn db_err(e: AskDbError, what: &str) -> Response {
    match e {
        AskDbError::NotFound => err(StatusCode::NOT_FOUND, "not_found", "ask not found"),
        AskDbError::NotClaimed(s) => err(
            StatusCode::CONFLICT,
            "not_claimed",
            format!("the ask is {s}, not claimed"),
        ),
        AskDbError::Sql(e) => {
            tracing::error!(error = %e, "{what} failed");
            err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "internal error",
            )
        }
    }
}

/// An ask as the ticket reads it. A stored proposal or check that no longer
/// decodes is left out rather than failing the read.
pub fn view(r: &AskRow) -> AnalystAskView {
    AnalystAskView {
        id: r.id.clone(),
        status: r.status.clone(),
        instrument_id: r.instrument_id.clone(),
        side: r.side.clone(),
        entry: r.entry.normalize(),
        from_quote: r.from_quote,
        created_at_ns: r.created_at.timestamp_nanos_opt().unwrap_or(0),
        proposal: r
            .proposal
            .clone()
            .and_then(|v| serde_json::from_value(v).ok()),
        model: r.model.clone(),
        check: r
            .check_result
            .clone()
            .and_then(|v| serde_json::from_value(v).ok()),
        error: r.error.clone(),
        cost_usd: (r.cost_usd > Decimal::ZERO).then(|| r.cost_usd.normalize()),
    }
}

/// The facts the analyst is handed, from the computation the rule-based
/// suggestion came from: the newest `bars_shown` completed bars, the ATR,
/// the rule's own levels and the gap tails the gate trusts. `None` when that
/// computation produced no levels (too few bars, no venue symbol).
pub fn context_from(
    c: &crate::submit::levels::Computed,
    instrument_id: &str,
    from_quote: bool,
    bars_shown: usize,
) -> Option<AnalystContext> {
    let (symbol, atr) = (c.symbol.clone()?, c.atr?);
    let stop = c.view.stop.as_deref()?.parse().ok()?;
    let target = c.view.target.as_deref()?.parse().ok()?;
    let skip = c.bars.len().saturating_sub(bars_shown);
    let bars = c.bars[skip..]
        .iter()
        .map(|b| AnalystBar {
            date: chrono::NaiveDate::from_num_days_from_ce_opt(b.session_date)
                .map(|d| d.to_string())
                .unwrap_or_default(),
            high: b.ohlc.high,
            low: b.ohlc.low,
            close: b.ohlc.close,
        })
        .collect();
    Some(AnalystContext {
        instrument_id: instrument_id.to_string(),
        symbol,
        side: match c.direction {
            Direction::Long => "buy".into(),
            Direction::Short => "sell".into(),
        },
        entry: c.entry,
        from_quote,
        atr14: atr.round_dp(4).normalize(),
        bars,
        rule_stop: stop,
        rule_target: target,
        gap_p1_pct: c.gap.as_ref().map(|g| g.0),
        gap_p99_pct: c.gap.as_ref().and_then(|g| g.1),
        gap_samples: c.gap.as_ref().map(|g| g.2),
    })
}

/// `POST /market/levels/{instrument_id}/analyst`: queue an ask. Humans only;
/// mounted in the submission arm beside `GET /market/levels`, whose bars it
/// shares.
pub async fn create(
    State(st): State<SubmitState>,
    Extension(levels): Extension<Arc<LevelsState>>,
    Extension(analyst): Extension<AnalystState>,
    Extension(user): Extension<AuthedUser>,
    Path(instrument_id): Path<String>,
    Json(req): Json<NewAnalystAsk>,
) -> Response {
    if !analyst.cfg.enabled {
        return err(
            StatusCode::SERVICE_UNAVAILABLE,
            "analyst_off",
            "the analyst is not armed on this host",
        );
    }
    let computed = match compute(
        &st,
        &levels,
        &instrument_id,
        &req.side,
        &req.entry.to_string(),
    )
    .await
    {
        Ok(c) => c,
        Err(refused) => return *refused,
    };
    let Some(context) = context_from(
        &computed,
        &instrument_id,
        req.from_quote,
        analyst.cfg.bars_shown,
    ) else {
        let why = computed
            .view
            .unavailable_reason
            .clone()
            .unwrap_or_else(|| "no levels for this instrument".into());
        return err(StatusCode::UNPROCESSABLE_ENTITY, "no_levels", why);
    };
    let created = db::create(
        &analyst.pool,
        db::NewAsk {
            instrument_id: &instrument_id,
            side: &context.side,
            entry: context.entry,
            from_quote: req.from_quote,
            context: &context,
            created_by: &user.username,
        },
        analyst.cfg.max_open,
        analyst.cfg.daily_max,
        et_day_start(Utc::now()),
        analyst.cfg.queue_secs,
    )
    .await;
    match created {
        Ok(Ok(row)) => {
            metrics::counter!("levels_asks_total", "outcome" => "queued").increment(1);
            (StatusCode::CREATED, Json(json!({ "ask": view(&row) }))).into_response()
        }
        Ok(Err(CreateRefused::TooManyOpen { open, max })) => {
            metrics::counter!("levels_asks_total", "outcome" => "too_many_open").increment(1);
            err(
                StatusCode::CONFLICT,
                "too_many_open",
                format!("{open} asks are already waiting (at most {max})"),
            )
        }
        Ok(Err(CreateRefused::DailyMax { today, max })) => {
            metrics::counter!("levels_asks_total", "outcome" => "daily_max").increment(1);
            err(
                StatusCode::CONFLICT,
                "daily_max",
                format!("{today} asks today, the most the day allows ({max})"),
            )
        }
        Err(e) => db_err(e, "create levels ask"),
    }
}

async fn get_one(State(st): State<AnalystState>, Path(id): Path<String>) -> Response {
    if !db::is_ask_id(&id) {
        return err(StatusCode::NOT_FOUND, "not_found", "ask not found");
    }
    match db::get(&st.pool, &id, st.cfg.queue_secs).await {
        Ok(row) => Json(view(&row)).into_response(),
        Err(e) => db_err(e, "read levels ask"),
    }
}

#[derive(Debug, Deserialize)]
struct ClaimReq {
    #[serde(with = "rust_decimal::serde::str")]
    run_cap_usd: Decimal,
}

async fn claim(State(st): State<AnalystState>, Json(req): Json<ClaimReq>) -> Response {
    if req.run_cap_usd <= Decimal::ZERO {
        return err(
            StatusCode::BAD_REQUEST,
            "bad_run_cap",
            "run_cap_usd must be positive",
        );
    }
    match db::claim(
        &st.pool,
        req.run_cap_usd,
        st.cfg.daily_cost_cap_usd,
        et_day_start(Utc::now()),
        st.cfg.queue_secs,
        st.cfg.lease_secs,
    )
    .await
    {
        Ok(Claim::Nothing) => StatusCode::NO_CONTENT.into_response(),
        Ok(Claim::BudgetExhausted {
            spent,
            reserved,
            cap,
        }) => {
            metrics::counter!("levels_asks_claim_refused_budget_total").increment(1);
            (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "budget_exhausted",
                    "spent_usd": spent.to_string(),
                    "reserved_usd": reserved.to_string(),
                    "cap_usd": cap.to_string(),
                })),
            )
                .into_response()
        }
        Ok(Claim::Work { ask, remaining }) => Json(json!({
            "claimed": { "id": ask.id, "context": ask.context },
            "remaining_usd": remaining.to_string(),
        }))
        .into_response(),
        Err(e) => db_err(e, "claim levels ask"),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResultReq {
    run: AnalystRun,
    proposal: AnalystProposal,
}

/// The analyst's proposal, checked here before it is stored: whatever the
/// worker made of it, the ticket shows core-api's check.
pub fn check_against(context: &AnalystContext, p: &AnalystProposal) -> AnalystCheck {
    let direction = if context.side == "sell" {
        Direction::Short
    } else {
        Direction::Long
    };
    trade_idea::levels::check_analyst(
        direction,
        context.entry,
        context.atr14,
        p,
        &trade_idea::levels::AnalystLimits::default(),
    )
}

async fn result(
    State(st): State<AnalystState>,
    Path(id): Path<String>,
    Json(req): Json<ResultReq>,
) -> Response {
    if !db::is_ask_id(&id) {
        return err(StatusCode::NOT_FOUND, "not_found", "ask not found");
    }
    let row = match db::get(&st.pool, &id, st.cfg.queue_secs).await {
        Ok(r) => r,
        Err(e) => return db_err(e, "read levels ask"),
    };
    let context: AnalystContext = match serde_json::from_value(row.context.clone()) {
        Ok(c) => c,
        Err(e) => {
            tracing::error!(error = %e, id = %id, "levels ask: stored context does not decode");
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "internal error",
            );
        }
    };
    let proposal = AnalystProposal {
        rationale: clip_rationale(&req.proposal.rationale),
        ..req.proposal
    };
    let check = check_against(&context, &proposal);
    match db::report_result(&st.pool, &id, &req.run, &proposal, &check).await {
        Ok(row) => {
            let outcome = if check.ok { "usable" } else { "refused" };
            metrics::counter!("levels_asks_answered_total", "check" => outcome).increment(1);
            Json(view(&row)).into_response()
        }
        Err(e) => db_err(e, "record levels ask result"),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FailReq {
    run: AnalystRun,
    error: String,
}

async fn fail(
    State(st): State<AnalystState>,
    Path(id): Path<String>,
    Json(req): Json<FailReq>,
) -> Response {
    if !db::is_ask_id(&id) {
        return err(StatusCode::NOT_FOUND, "not_found", "ask not found");
    }
    let error: String = req.error.trim().chars().take(300).collect();
    match db::report_fail(&st.pool, &id, &req.run, &error).await {
        Ok(row) => {
            metrics::counter!("levels_asks_failed_total").increment(1);
            Json(view(&row)).into_response()
        }
        Err(e) => db_err(e, "record levels ask failure"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::submit::alpaca::DailyBar;
    use crate::submit::levels::{Computed, LevelsView};
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn computed(stop: Option<&str>, atr: Option<&str>) -> Computed {
        let view = LevelsView {
            instrument_id: "AAPL.US".into(),
            side: "buy",
            entry: "100".into(),
            checked_at_ns: 0,
            available: stop.is_some(),
            unavailable_reason: None,
            atr14: atr.map(str::to_string),
            bars_used: 3,
            bars_through: None,
            bars_feed: None,
            bars_feed_refused: None,
            atr_mult: "1".into(),
            reward_mult: "2".into(),
            stop: stop.map(str::to_string),
            target: stop.map(|_| "104".to_string()),
            risk_per_unit: None,
            reward_per_unit: None,
            risk_reward: None,
            stop_distance_pct: None,
            gap: None,
            gap_unknown_reason: None,
            gap_wider_than_stop: false,
        };
        let bar = |day: i32, c: &str| DailyBar {
            session_date: day,
            ohlc: trade_idea::levels::Ohlc {
                high: d(c) + Decimal::ONE,
                low: d(c) - Decimal::ONE,
                close: d(c),
            },
        };
        Computed {
            view,
            symbol: Some("AAPL".into()),
            direction: Direction::Long,
            entry: d("100"),
            bars: vec![bar(739_000, "98"), bar(739_001, "99"), bar(739_002, "100")],
            atr: atr.map(d),
            gap: Some((d("-3.1"), Some(d("2.8")), 752)),
        }
    }

    /// The analyst is handed core-api's own facts, the newest bars only.
    #[test]
    fn the_context_is_the_rule_computations_own_facts() {
        let c = context_from(&computed(Some("98"), Some("2.123456")), "AAPL.US", true, 2)
            .expect("a context");
        assert_eq!(c.side, "buy");
        assert_eq!((c.entry, c.atr14), (d("100"), d("2.1235")));
        assert_eq!((c.rule_stop, c.rule_target), (d("98"), d("104")));
        assert_eq!(c.bars.len(), 2, "the newest two");
        assert_eq!(c.bars[1].close, d("100"));
        assert!(c.bars[0].date.starts_with("20"), "{}", c.bars[0].date);
        assert_eq!(c.gap_p1_pct, Some(d("-3.1")));
        assert!(c.from_quote);
        // No levels, or no ATR: nothing to hand over.
        assert!(context_from(&computed(None, Some("2")), "AAPL.US", false, 30).is_none());
        assert!(context_from(&computed(Some("98"), None), "AAPL.US", false, 30).is_none());
    }

    #[test]
    fn a_proposal_is_checked_against_the_asks_own_entry_and_atr() {
        let ctx = context_from(&computed(Some("98"), Some("2")), "AAPL.US", false, 30).unwrap();
        let p = |stop: &str, target: &str| AnalystProposal {
            stop: d(stop),
            target: d(target),
            stated_risk_reward: None,
            rationale: "r".into(),
        };
        assert!(check_against(&ctx, &p("97", "106")).ok);
        let bad = check_against(&ctx, &p("99.5", "100.5"));
        assert!(!bad.ok && bad.reasons.len() >= 2, "{:?}", bad.reasons);
    }
}
