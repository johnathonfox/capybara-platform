//! The index watch's routes (DECISIONS 44).
//!
//! Service (index-watch and agent-runner, `BOT_SERVICE_TOKEN`):
//! - `POST /watch/events`, `POST /watch/news`, `PUT /watch/board`;
//! - `POST /watch/news/claim`, `POST /watch/news/{id}/triage`,
//!   `POST /watch/news/{id}/fail`.
//!
//! Reads (any authenticated caller: the web UI, telegram-bot):
//! - `GET /watch/board`, `GET /watch/events`, `GET /watch/events/latest`,
//!   `GET /watch/news`, `GET /watch/budget`, `GET /watch/sweeps`.
//!
//! The sweep (agent-runner's sweep worker, service token):
//! `POST /watch/sweep/claim`, `POST /watch/sweep/{id}/report`,
//! `POST /watch/sweep/{id}/fail`.
//!
//! The constituents' earnings (index-watch, service token): `POST
//! /watch/earnings`; read with `GET /watch/earnings`. Their EPS history:
//! `POST /watch/eps-surprises`, read with `GET /watch/earnings?symbol=`.
//!
//! The funds' flows (index-watch, service token): `POST /watch/short-volume`,
//! `GET /watch/short-volume/days`; read with `GET /watch/flows`.
//!
//! The daily brief (agent-runner's morning worker, service token):
//! `POST /watch/morning/claim`, `POST /watch/morning/{id}/report`,
//! `POST /watch/morning/{id}/fail`; read with `GET /watch/morning`.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use chrono::Utc;
use contracts::watch::{
    DeskScores, MorningReport, NewGrade, NewRecommendation, NewWatchEvent, NewWatchNews,
    ShortVolumeDay, SweepReport, TriageBudget, TriageFailure, TriageReport, WatchBoard,
    WatchEarnings, WatchHeartbeat, MAX_BATCH,
};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::json;

use super::db::{self, Claim, EventQuery, WatchDbError};
use super::desk::{self, GradeError};
use super::{morning, review, sweep, WatchConfig};
use crate::ideas::{guard, state::et_day_start};

#[derive(Clone)]
pub struct WatchState {
    pub pool: sqlx::PgPool,
    pub cfg: Arc<WatchConfig>,
}

pub fn router(st: WatchState) -> Router {
    let service = Router::new()
        .route("/watch/events", post(post_events))
        .route("/watch/news", post(post_news))
        .route("/watch/board", put(put_board))
        .route("/watch/news/claim", post(claim))
        .route("/watch/news/{id}/triage", post(triage))
        .route("/watch/news/{id}/fail", post(fail))
        .route("/watch/scores", post(post_scores))
        .route("/watch/recommendations", post(post_recommendation))
        .route("/watch/recommendations/{id}/grades", post(post_grade))
        .route("/watch/sweep/claim", post(sweep_claim))
        .route("/watch/sweep/{id}/report", post(sweep_report))
        .route("/watch/sweep/{id}/fail", post(sweep_fail))
        .route("/watch/earnings", post(post_earnings))
        .route("/watch/eps-surprises", post(post_eps_surprises))
        .route("/watch/fundamentals", post(post_fundamentals))
        .route("/watch/short-volume", post(post_short_volume))
        .route("/watch/short-volume/days", get(short_volume_days))
        .route("/watch/morning/claim", post(morning_claim))
        .route("/watch/morning/{id}/report", post(morning_report))
        .route("/watch/morning/{id}/fail", post(morning_fail))
        .route("/watch/review/claim", post(review_claim))
        .route("/watch/review/{id}/report", post(review_report))
        .route("/watch/review/{id}/fail", post(review_fail))
        .layer(axum::middleware::from_fn(guard::require_service))
        .with_state(st.clone());
    let reads = Router::new()
        .route("/watch/board", get(get_board))
        .route("/watch/events", get(list_events))
        .route("/watch/events/latest", get(latest_event))
        .route("/watch/news", get(list_news))
        .route("/watch/budget", get(budget))
        .route("/watch/scores/latest", get(latest_scores))
        .route("/watch/scores/history", get(score_history))
        .route("/watch/recommendations", get(list_recommendations))
        .route("/watch/recommendations/open-grades", get(open_grades))
        .route("/watch/recommendations/record", get(record))
        .route("/watch/sweeps", get(list_sweeps))
        .route("/watch/morning", get(list_morning))
        .route("/watch/reviews", get(list_reviews))
        .route("/watch/flows", get(get_flows))
        .route("/watch/earnings", get(get_earnings))
        .route("/watch/fundamentals", get(get_fundamentals))
        .with_state(st);
    service.merge(reads)
}

fn err(code: StatusCode, error: &str, message: impl Into<String>) -> Response {
    (
        code,
        Json(json!({ "error": error, "message": message.into() })),
    )
        .into_response()
}

fn internal(e: impl std::fmt::Display, what: &str) -> Response {
    tracing::error!(error = %e, "watch: {what} failed");
    err(StatusCode::INTERNAL_SERVER_ERROR, "internal", "internal")
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EventsReq {
    events: Vec<NewWatchEvent>,
}

async fn post_events(State(st): State<WatchState>, Json(req): Json<EventsReq>) -> Response {
    if req.events.len() > MAX_BATCH {
        return err(
            StatusCode::BAD_REQUEST,
            "too_many",
            format!("at most {MAX_BATCH}"),
        );
    }
    for e in &req.events {
        if let Err(why) = db::check_event(e) {
            return err(StatusCode::BAD_REQUEST, "bad_event", why);
        }
    }
    match db::insert_events(&st.pool, &req.events).await {
        Ok(n) => {
            metrics::counter!("watch_events_inserted_total").increment(n);
            Json(json!({ "inserted": n })).into_response()
        }
        Err(e) => internal(e, "insert events"),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NewsReq {
    items: Vec<NewWatchNews>,
}

async fn post_news(State(st): State<WatchState>, Json(req): Json<NewsReq>) -> Response {
    if req.items.len() > MAX_BATCH {
        return err(
            StatusCode::BAD_REQUEST,
            "too_many",
            format!("at most {MAX_BATCH}"),
        );
    }
    for n in &req.items {
        if let Err(why) = db::check_news(n) {
            return err(StatusCode::BAD_REQUEST, "bad_news", why);
        }
    }
    match db::insert_news(
        &st.pool,
        &req.items,
        st.cfg.triage_enabled,
        st.cfg.horizon_secs,
        Utc::now(),
    )
    .await
    {
        Ok(n) => {
            metrics::counter!("watch_news_inserted_total").increment(n);
            Json(json!({ "inserted": n })).into_response()
        }
        Err(e) => internal(e, "insert news"),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BoardReq {
    board: WatchBoard,
    heartbeat: WatchHeartbeat,
}

async fn put_board(State(st): State<WatchState>, Json(req): Json<BoardReq>) -> Response {
    let (Ok(board), Ok(hb)) = (
        serde_json::to_value(&req.board),
        serde_json::to_value(&req.heartbeat),
    ) else {
        return err(StatusCode::BAD_REQUEST, "bad_board", "unserialisable");
    };
    match db::put_board(&st.pool, &board, &hb).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => internal(e, "put board"),
    }
}

async fn get_board(State(st): State<WatchState>) -> Response {
    match db::get_board(&st.pool).await {
        Ok(None) => {
            Json(json!({ "board": null, "heartbeat": null, "updated_at_ns": null })).into_response()
        }
        Ok(Some((board, hb, at))) => Json(json!({
            "board": board,
            "heartbeat": hb,
            "updated_at_ns": at.timestamp_nanos_opt(),
        }))
        .into_response(),
        Err(e) => internal(e, "get board"),
    }
}

#[derive(Debug, Deserialize)]
struct EventsParams {
    after_id: Option<i64>,
    symbol: Option<String>,
    #[serde(default)]
    notify: bool,
    limit: Option<i64>,
}

async fn list_events(State(st): State<WatchState>, Query(p): Query<EventsParams>) -> Response {
    let q = EventQuery {
        after_id: p.after_id,
        symbol: p.symbol.filter(|s| !s.is_empty()),
        notify_only: p.notify,
        limit: p.limit.unwrap_or(100),
    };
    match db::list_events(&st.pool, &q).await {
        Ok(events) => Json(json!({ "events": events })).into_response(),
        Err(e) => internal(e, "list events"),
    }
}

async fn latest_event(State(st): State<WatchState>) -> Response {
    match db::latest_event_id(&st.pool).await {
        Ok(id) => Json(json!({ "id": id })).into_response(),
        Err(e) => internal(e, "latest event"),
    }
}

#[derive(Debug, Deserialize)]
struct NewsParams {
    symbol: Option<String>,
    limit: Option<i64>,
}

async fn list_news(State(st): State<WatchState>, Query(p): Query<NewsParams>) -> Response {
    let symbol = p.symbol.filter(|s| !s.is_empty());
    match db::list_news(&st.pool, symbol.as_deref(), p.limit.unwrap_or(100)).await {
        Ok(items) => Json(json!({ "items": items })).into_response(),
        Err(e) => internal(e, "list news"),
    }
}

async fn budget(State(st): State<WatchState>) -> Response {
    let now = Utc::now();
    let day = now
        .with_timezone(&chrono_tz::America::New_York)
        .date_naive()
        .to_string();
    match db::budget(&st.pool, et_day_start(now)).await {
        Ok((spent, reserved, pending)) => Json(json!({
            "budget": TriageBudget {
                day,
                spent_usd: spent,
                reserved_usd: reserved,
                cap_usd: st.cfg.daily_cost_cap_usd,
                pending,
            },
            "triage_enabled": st.cfg.triage_enabled,
            "sweep_enabled": st.cfg.sweep.enabled,
            "morning_enabled": st.cfg.morning.enabled,
            "review_enabled": st.cfg.review.enabled,
        }))
        .into_response(),
        Err(e) => internal(e, "budget"),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimReq {
    run_cap_usd: Decimal,
}

async fn claim(State(st): State<WatchState>, Json(req): Json<ClaimReq>) -> Response {
    if !st.cfg.triage_enabled {
        return StatusCode::NO_CONTENT.into_response();
    }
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
            metrics::counter!("watch_triage_claim_refused_budget_total").increment(1);
            (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "budget_exhausted",
                    "spent_usd": spent,
                    "reserved_usd": reserved,
                    "cap_usd": cap,
                })),
            )
                .into_response()
        }
        Ok(Claim::Work { item, remaining }) => {
            Json(json!({ "item": item, "remaining_usd": remaining })).into_response()
        }
        Err(e) => internal(e, "claim"),
    }
}

fn db_err(e: WatchDbError, what: &str) -> Response {
    match e {
        WatchDbError::NotFound => err(StatusCode::NOT_FOUND, "not_found", "no such item"),
        WatchDbError::NotClaimed(s) => err(
            StatusCode::CONFLICT,
            "not_claimed",
            format!("item is {s}, not claimed"),
        ),
        WatchDbError::Sql(e) => internal(e, what),
    }
}

async fn triage(
    State(st): State<WatchState>,
    Path(id): Path<i64>,
    Json(rep): Json<TriageReport>,
) -> Response {
    if let Err(why) = rep.triage.check_labels() {
        // A label outside the closed set is the worker's bug: fail the item
        // at what it cost rather than store a label nothing can read.
        let _ = db::fail(
            &st.pool,
            id,
            rep.cost_usd,
            "bad_labels",
            rep.fingerprint.as_ref(),
        )
        .await;
        return err(StatusCode::BAD_REQUEST, "bad_labels", why);
    }
    match db::report(&st.pool, id, &rep).await {
        Ok((item, event)) => {
            metrics::counter!("watch_triage_total", "outcome" => if event.is_some() { "event" } else { "quiet" })
                .increment(1);
            Json(json!({ "item": item, "event": event })).into_response()
        }
        Err(e) => db_err(e, "triage"),
    }
}

async fn fail(
    State(st): State<WatchState>,
    Path(id): Path<i64>,
    Json(f): Json<TriageFailure>,
) -> Response {
    match db::fail(&st.pool, id, f.cost_usd, &f.error, f.fingerprint.as_ref()).await {
        Ok(()) => {
            metrics::counter!("watch_triage_total", "outcome" => "failed").increment(1);
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => db_err(e, "fail"),
    }
}

// ---------------------------------------------------------------------------
// The desk on the watch (DECISIONS 45).

async fn post_scores(State(st): State<WatchState>, Json(s): Json<DeskScores>) -> Response {
    match desk::insert_scores(&st.pool, &s).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => internal(e, "insert scores"),
    }
}

async fn latest_scores(State(st): State<WatchState>) -> Response {
    match desk::latest_scores(&st.pool).await {
        Ok(s) => Json(json!({ "scores": s })).into_response(),
        Err(e) => internal(e, "latest scores"),
    }
}

#[derive(Debug, Deserialize)]
struct HistoryParams {
    hours: Option<i64>,
}

async fn score_history(State(st): State<WatchState>, Query(p): Query<HistoryParams>) -> Response {
    match desk::score_history(&st.pool, p.hours.unwrap_or(48)).await {
        Ok(points) => Json(json!({ "points": points })).into_response(),
        Err(e) => internal(e, "score history"),
    }
}

async fn post_recommendation(
    State(st): State<WatchState>,
    Json(r): Json<NewRecommendation>,
) -> Response {
    if let Err(why) = desk::check_recommendation(&r) {
        return err(StatusCode::BAD_REQUEST, "bad_recommendation", why);
    }
    match desk::insert_recommendation(&st.pool, &r).await {
        Ok(id) => {
            if id.is_some() {
                metrics::counter!("watch_recommendations_total", "source" => r.source.clone())
                    .increment(1);
            }
            Json(json!({ "id": id, "inserted": id.is_some() })).into_response()
        }
        Err(e) => internal(e, "insert recommendation"),
    }
}

#[derive(Debug, Deserialize)]
struct RecParams {
    source: Option<String>,
    limit: Option<i64>,
    /// Only those after this id, oldest first (telegram-bot's cursor).
    after_id: Option<i64>,
}

async fn list_recommendations(
    State(st): State<WatchState>,
    Query(p): Query<RecParams>,
) -> Response {
    let source = p.source.filter(|s| !s.is_empty());
    match desk::list_recommendations_after(
        &st.pool,
        source.as_deref(),
        p.after_id,
        p.limit.unwrap_or(50),
    )
    .await
    {
        Ok(recs) => Json(json!({ "recommendations": recs })).into_response(),
        Err(e) => internal(e, "list recommendations"),
    }
}

async fn open_grades(State(st): State<WatchState>) -> Response {
    match desk::open_grades(&st.pool).await {
        Ok(open) => Json(json!({ "open": open })).into_response(),
        Err(e) => internal(e, "open grades"),
    }
}

async fn post_grade(
    State(st): State<WatchState>,
    Path(id): Path<i64>,
    Json(g): Json<NewGrade>,
) -> Response {
    match desk::insert_grade(&st.pool, id, &g).await {
        Ok(grade) => Json(json!({ "grade": grade })).into_response(),
        Err(GradeError::NotFound) => {
            err(StatusCode::NOT_FOUND, "not_found", "no such recommendation")
        }
        Err(GradeError::Bad(why)) => err(StatusCode::BAD_REQUEST, "bad_grade", why),
        Err(GradeError::Sql(e)) => internal(e, "insert grade"),
    }
}

async fn record(State(st): State<WatchState>) -> Response {
    let read = async {
        Ok::<_, sqlx::Error>(json!({
            "record": desk::record(&st.pool).await?,
            "versions": desk::record_versions(&st.pool).await?,
            "agents": desk::record_agents(&st.pool).await?,
        }))
    };
    match read.await {
        Ok(v) => Json(v).into_response(),
        Err(e) => internal(e, "record"),
    }
}

// ---------------------------------------------------------------------------
// The sweep (DECISIONS 45, W5).

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SweepClaimReq {
    cheap_cap_usd: Decimal,
    frontier_cap_usd: Decimal,
}

fn sweep_err(e: sweep::SweepError, what: &str) -> Response {
    match e {
        sweep::SweepError::NotFound => err(StatusCode::NOT_FOUND, "not_found", "no such sweep"),
        sweep::SweepError::NotClaimed(s) => err(
            StatusCode::CONFLICT,
            "not_claimed",
            format!("sweep is {s}, not claimed"),
        ),
        sweep::SweepError::Bad(why) => err(StatusCode::BAD_REQUEST, "bad_output", why),
        sweep::SweepError::Sql(e) => internal(e, what),
    }
}

async fn sweep_claim(State(st): State<WatchState>, Json(req): Json<SweepClaimReq>) -> Response {
    if !st.cfg.sweep.enabled {
        return StatusCode::NO_CONTENT.into_response();
    }
    if req.cheap_cap_usd <= Decimal::ZERO || req.frontier_cap_usd <= Decimal::ZERO {
        return err(
            StatusCode::BAD_REQUEST,
            "bad_run_cap",
            "run caps must be positive",
        );
    }
    let now = Utc::now();
    match sweep::claim(
        &st.pool,
        &st.cfg.sweep,
        req.cheap_cap_usd,
        req.frontier_cap_usd,
        st.cfg.daily_cost_cap_usd,
        et_day_start(now),
        now,
    )
    .await
    {
        Ok(sweep::Claim::NotDue) => StatusCode::NO_CONTENT.into_response(),
        Ok(sweep::Claim::BudgetExhausted {
            spent,
            reserved,
            cap,
        }) => {
            metrics::counter!("watch_sweep_claim_refused_budget_total").increment(1);
            (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "budget_exhausted",
                    "spent_usd": spent,
                    "reserved_usd": reserved,
                    "cap_usd": cap,
                })),
            )
                .into_response()
        }
        Ok(sweep::Claim::Work(c)) => Json(json!({ "sweep": c })).into_response(),
        Err(e) => sweep_err(e, "sweep claim"),
    }
}

async fn sweep_report(
    State(st): State<WatchState>,
    Path(id): Path<i64>,
    Json(rep): Json<SweepReport>,
) -> Response {
    if let Err(why) = rep.output.check() {
        // The worker validates before reporting; one that slips through is
        // its bug, and the sweep fails at what it cost.
        let _ = sweep::fail(
            &st.pool,
            id,
            rep.cost_usd,
            "bad_output",
            rep.fingerprint.as_ref(),
        )
        .await;
        return err(StatusCode::BAD_REQUEST, "bad_output", why);
    }
    match sweep::report(&st.pool, id, &rep).await {
        Ok(rec) => {
            metrics::counter!("watch_sweep_total", "outcome" => if rec.is_some() { "recommendation" } else { "unchanged" })
                .increment(1);
            Json(json!({ "recommendation_id": rec })).into_response()
        }
        Err(e) => sweep_err(e, "sweep report"),
    }
}

async fn sweep_fail(
    State(st): State<WatchState>,
    Path(id): Path<i64>,
    Json(f): Json<TriageFailure>,
) -> Response {
    match sweep::fail(&st.pool, id, f.cost_usd, &f.error, f.fingerprint.as_ref()).await {
        Ok(()) => {
            metrics::counter!("watch_sweep_total", "outcome" => "failed").increment(1);
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => sweep_err(e, "sweep fail"),
    }
}

#[derive(Debug, Deserialize)]
struct SweepListParams {
    limit: Option<i64>,
}

async fn list_sweeps(State(st): State<WatchState>, Query(p): Query<SweepListParams>) -> Response {
    match sweep::list(&st.pool, p.limit.unwrap_or(10)).await {
        Ok(sweeps) => {
            Json(json!({ "sweeps": sweeps, "enabled": st.cfg.sweep.enabled })).into_response()
        }
        Err(e) => internal(e, "list sweeps"),
    }
}

// ---------------------------------------------------------------------------
// The daily brief (DECISIONS 45, W6).

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MorningClaimReq {
    run_cap_usd: Decimal,
}

// ---------------------------------------------------------------------------
// The frontier take on a page (W3).

fn review_err(e: review::ReviewError, what: &str) -> Response {
    match e {
        review::ReviewError::NotFound => err(StatusCode::NOT_FOUND, "not_found", "no such review"),
        review::ReviewError::NotClaimed(s) => err(
            StatusCode::CONFLICT,
            "not_claimed",
            format!("review is {s}, not claimed"),
        ),
        review::ReviewError::Bad(why) => err(StatusCode::BAD_REQUEST, "bad_output", why),
        review::ReviewError::Sql(e) => internal(e, what),
    }
}

async fn review_claim(State(st): State<WatchState>, Json(req): Json<MorningClaimReq>) -> Response {
    if !st.cfg.review.enabled {
        return StatusCode::NO_CONTENT.into_response();
    }
    if req.run_cap_usd <= Decimal::ZERO {
        return err(
            StatusCode::BAD_REQUEST,
            "bad_run_cap",
            "run_cap_usd must be positive",
        );
    }
    let now = Utc::now();
    match review::claim(
        &st.pool,
        &st.cfg.review,
        req.run_cap_usd,
        st.cfg.daily_cost_cap_usd,
        et_day_start(now),
        now,
    )
    .await
    {
        Ok(review::Claim::NotDue) => StatusCode::NO_CONTENT.into_response(),
        Ok(review::Claim::BudgetExhausted {
            spent,
            reserved,
            cap,
        }) => {
            metrics::counter!("watch_review_claim_refused_budget_total").increment(1);
            (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "budget_exhausted",
                    "spent_usd": spent,
                    "reserved_usd": reserved,
                    "cap_usd": cap,
                })),
            )
                .into_response()
        }
        Ok(review::Claim::Work(c)) => Json(json!({ "review": c })).into_response(),
        Err(e) => review_err(e, "review claim"),
    }
}

async fn review_report(
    State(st): State<WatchState>,
    Path(id): Path<i64>,
    Json(rep): Json<contracts::watch::ReviewReport>,
) -> Response {
    if let Err(why) = rep.output.check() {
        let _ = review::fail(
            &st.pool,
            id,
            rep.cost_usd,
            "bad_output",
            rep.fingerprint.as_ref(),
        )
        .await;
        return err(StatusCode::BAD_REQUEST, "bad_output", why);
    }
    match review::report(&st.pool, id, &rep).await {
        Ok(()) => {
            metrics::counter!("watch_review_total", "outcome" => "done").increment(1);
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => review_err(e, "review report"),
    }
}

async fn review_fail(
    State(st): State<WatchState>,
    Path(id): Path<i64>,
    Json(f): Json<TriageFailure>,
) -> Response {
    match review::fail(&st.pool, id, f.cost_usd, &f.error, f.fingerprint.as_ref()).await {
        Ok(()) => {
            metrics::counter!("watch_review_total", "outcome" => "failed").increment(1);
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => review_err(e, "review fail"),
    }
}

#[derive(Debug, Deserialize)]
struct ReviewsQuery {
    after_id: Option<i64>,
    limit: Option<i64>,
}

/// Finished reviews: `after_id` for the bot's cursor (oldest first),
/// otherwise the newest.
async fn list_reviews(State(st): State<WatchState>, Query(q): Query<ReviewsQuery>) -> Response {
    match review::list_done(&st.pool, q.after_id, q.limit.unwrap_or(20)).await {
        Ok(r) => Json(json!({ "reviews": r })).into_response(),
        Err(e) => internal(e, "reviews"),
    }
}

fn morning_err(e: morning::MorningError, what: &str) -> Response {
    match e {
        morning::MorningError::NotFound => err(StatusCode::NOT_FOUND, "not_found", "no such brief"),
        morning::MorningError::NotClaimed(s) => err(
            StatusCode::CONFLICT,
            "not_claimed",
            format!("brief is {s}, not claimed"),
        ),
        morning::MorningError::Bad(why) => err(StatusCode::BAD_REQUEST, "bad_output", why),
        morning::MorningError::Sql(e) => internal(e, what),
    }
}

async fn morning_claim(State(st): State<WatchState>, Json(req): Json<MorningClaimReq>) -> Response {
    if !st.cfg.morning.enabled {
        return StatusCode::NO_CONTENT.into_response();
    }
    if req.run_cap_usd <= Decimal::ZERO {
        return err(
            StatusCode::BAD_REQUEST,
            "bad_run_cap",
            "run_cap_usd must be positive",
        );
    }
    let now = Utc::now();
    match morning::claim(
        &st.pool,
        &st.cfg.morning,
        req.run_cap_usd,
        st.cfg.daily_cost_cap_usd,
        et_day_start(now),
        now,
    )
    .await
    {
        Ok(morning::Claim::NotDue) => StatusCode::NO_CONTENT.into_response(),
        Ok(morning::Claim::BudgetExhausted {
            spent,
            reserved,
            cap,
        }) => {
            metrics::counter!("watch_morning_claim_refused_budget_total").increment(1);
            (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "budget_exhausted",
                    "spent_usd": spent,
                    "reserved_usd": reserved,
                    "cap_usd": cap,
                })),
            )
                .into_response()
        }
        Ok(morning::Claim::Work(c)) => Json(json!({ "brief": c })).into_response(),
        Err(e) => morning_err(e, "morning claim"),
    }
}

async fn morning_report(
    State(st): State<WatchState>,
    Path(id): Path<i64>,
    Json(rep): Json<MorningReport>,
) -> Response {
    if let Err(why) = rep.output.check() {
        let _ = morning::fail(
            &st.pool,
            id,
            rep.cost_usd,
            "bad_output",
            rep.fingerprint.as_ref(),
        )
        .await;
        return err(StatusCode::BAD_REQUEST, "bad_output", why);
    }
    match morning::report(&st.pool, id, &rep).await {
        Ok(()) => {
            metrics::counter!("watch_morning_total", "outcome" => "done").increment(1);
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => morning_err(e, "morning report"),
    }
}

async fn morning_fail(
    State(st): State<WatchState>,
    Path(id): Path<i64>,
    Json(f): Json<TriageFailure>,
) -> Response {
    match morning::fail(&st.pool, id, f.cost_usd, &f.error, f.fingerprint.as_ref()).await {
        Ok(()) => {
            metrics::counter!("watch_morning_total", "outcome" => "failed").increment(1);
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => morning_err(e, "morning fail"),
    }
}

async fn list_morning(State(st): State<WatchState>, Query(p): Query<SweepListParams>) -> Response {
    match morning::list(&st.pool, p.limit.unwrap_or(7)).await {
        Ok(briefs) => Json(json!({ "briefs": briefs, "enabled": st.cfg.morning.enabled, "hour_pt": st.cfg.morning.hour_pt })).into_response(),
        Err(e) => internal(e, "list morning"),
    }
}

// ---------------------------------------------------------------------------
// The funds' flows (operator 2026-11-30): FINRA's daily short-sale volume.

async fn post_short_volume(
    State(st): State<WatchState>,
    Json(rows): Json<Vec<ShortVolumeDay>>,
) -> Response {
    if rows.len() > 500 {
        return err(StatusCode::BAD_REQUEST, "too_many", "at most 500 rows");
    }
    for r in &rows {
        if chrono::NaiveDate::parse_from_str(&r.day, "%Y-%m-%d").is_err()
            || r.symbol.is_empty()
            || r.symbol.len() > 14
            || r.short_volume < 0
            || r.short_exempt_volume < 0
            || r.total_volume < 0
            || r.short_volume > r.total_volume
        {
            return err(StatusCode::BAD_REQUEST, "bad_row", format!("{r:?}"));
        }
    }
    match db::upsert_short_volume(&st.pool, &rows).await {
        Ok(n) => Json(json!({ "stored": n })).into_response(),
        Err(e) => internal(e, "short volume"),
    }
}

#[derive(Debug, Deserialize)]
struct DaysParams {
    days: Option<i64>,
}

async fn short_volume_days(State(st): State<WatchState>, Query(p): Query<DaysParams>) -> Response {
    let since =
        Utc::now().date_naive() - chrono::Duration::days(p.days.unwrap_or(40).clamp(1, 120));
    match db::short_volume_days(&st.pool, since).await {
        Ok(days) => Json(json!({ "days": days })).into_response(),
        Err(e) => internal(e, "short volume days"),
    }
}

async fn get_flows(State(st): State<WatchState>) -> Response {
    let board = match db::get_board(&st.pool).await {
        Ok(b) => b.and_then(|(b, _, _)| serde_json::from_value::<WatchBoard>(b).ok()),
        Err(e) => return internal(e, "flows board"),
    };
    let mut tx = match st.pool.begin().await {
        Ok(t) => t,
        Err(e) => return internal(e, "flows"),
    };
    match sweep::flows(&mut tx, board.as_ref()).await {
        Ok(flows) => Json(json!({ "flows": flows })).into_response(),
        Err(e) => internal(e, "flows"),
    }
}

// ---------------------------------------------------------------------------
// The constituents' earnings (operator 2026-11-30: "1 and backlog 2").

async fn post_earnings(
    State(st): State<WatchState>,
    Json(rows): Json<Vec<WatchEarnings>>,
) -> Response {
    if rows.len() > 500 {
        return err(StatusCode::BAD_REQUEST, "too_many", "at most 500 rows");
    }
    for r in &rows {
        if chrono::NaiveDate::parse_from_str(&r.date, "%Y-%m-%d").is_err()
            || r.symbol.is_empty()
            || r.symbol.len() > 14
            || !contracts::watch::report_time::ALL.contains(&r.time.as_str())
        {
            return err(StatusCode::BAD_REQUEST, "bad_row", format!("{r:?}"));
        }
    }
    match db::upsert_earnings(&st.pool, &rows).await {
        Ok(n) => Json(json!({ "stored": n })).into_response(),
        Err(e) => internal(e, "earnings"),
    }
}

/// The constituents' EPS history (operator 2026-12-16), one row per fiscal
/// quarter.
async fn post_eps_surprises(
    State(st): State<WatchState>,
    Json(rows): Json<Vec<contracts::watch::WatchEpsSurprise>>,
) -> Response {
    if rows.len() > 500 {
        return err(StatusCode::BAD_REQUEST, "too_many", "at most 500 rows");
    }
    for r in &rows {
        if chrono::NaiveDate::parse_from_str(&r.period, "%Y-%m-%d").is_err()
            || !board_symbol(&r.symbol)
            || !(1..=4).contains(&r.fiscal_quarter)
            || !(1990..=2100).contains(&r.fiscal_year)
        {
            return err(StatusCode::BAD_REQUEST, "bad_row", format!("{r:?}"));
        }
    }
    match db::upsert_eps_surprises(&st.pool, &rows).await {
        Ok(n) => Json(json!({ "stored": n })).into_response(),
        Err(e) => internal(e, "eps surprises"),
    }
}

// ---------------------------------------------------------------------------
// The constituents' fundamentals (W11): index-watch posts, the brief reads.

async fn post_fundamentals(
    State(st): State<WatchState>,
    Json(rows): Json<Vec<contracts::watch::WatchFundamentals>>,
) -> Response {
    if rows.len() > 100 {
        return err(StatusCode::BAD_REQUEST, "too_many", "at most 100 rows");
    }
    for r in &rows {
        let raw_ok = r
            .raw
            .as_ref()
            .is_none_or(|v| v.is_object() && v.to_string().len() <= 64 * 1024);
        if chrono::NaiveDate::parse_from_str(&r.as_of, "%Y-%m-%d").is_err()
            || r.symbol.is_empty()
            || r.symbol.len() > 14
            || !raw_ok
        {
            return err(StatusCode::BAD_REQUEST, "bad_row", r.symbol.clone());
        }
    }
    match db::upsert_fundamentals(&st.pool, &rows).await {
        Ok(n) => Json(json!({ "stored": n })).into_response(),
        Err(e) => internal(e, "fundamentals"),
    }
}

#[derive(Debug, Deserialize)]
struct FundamentalsQuery {
    /// One symbol's stored row with Finnhub's raw `metric` object.
    raw: Option<String>,
}

/// The brief's section, every stored row, and (`?raw=SYM`) one row's raw
/// metrics: how the key names are checked against what Finnhub sent.
async fn get_fundamentals(
    State(st): State<WatchState>,
    Query(q): Query<FundamentalsQuery>,
) -> Response {
    let rows = match db::list_fundamentals(&st.pool, q.raw.is_some()).await {
        Ok(r) => r,
        Err(e) => return internal(e, "fundamentals"),
    };
    let board = match db::get_board(&st.pool).await {
        Ok(b) => b.and_then(|(b, _, _)| serde_json::from_value::<WatchBoard>(b).ok()),
        Err(e) => return internal(e, "fundamentals board"),
    };
    let section = board
        .as_ref()
        .and_then(|b| super::fundamentals::section(&rows, &b.weights));
    let raw = q
        .raw
        .as_deref()
        .and_then(|sym| rows.iter().find(|r| r.symbol == sym))
        .cloned();
    let rows: Vec<_> = rows
        .into_iter()
        .map(|mut r| {
            r.raw = None;
            r
        })
        .collect();
    Json(json!({ "fundamentals": section, "rows": rows, "raw": raw })).into_response()
}

/// The page's view: the same section the sweep and the brief read.
#[derive(Debug, Deserialize)]
struct EarningsQuery {
    /// One symbol's stored reports, newest first, instead of the section.
    symbol: Option<String>,
}

/// A symbol as the board spells it: 1-10 of A-Z, 0-9 and `.`.
fn board_symbol(s: &str) -> bool {
    (1..=10).contains(&s.len())
        && s.chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '.')
}

async fn get_earnings(State(st): State<WatchState>, Query(q): Query<EarningsQuery>) -> Response {
    if let Some(sym) = q.symbol {
        if !board_symbol(&sym) {
            return err(
                StatusCode::BAD_REQUEST,
                "bad_symbol",
                "symbol must be 1-10 of A-Z, 0-9 and .",
            );
        }
        let rows = match db::list_earnings_for(&st.pool, &sym, 12).await {
            Ok(r) => r,
            Err(e) => return internal(e, "symbol earnings"),
        };
        return match db::list_eps_surprises_for(&st.pool, &sym, 8).await {
            Ok(surprises) => Json(json!({ "rows": rows, "surprises": surprises })).into_response(),
            Err(e) => internal(e, "eps surprises"),
        };
    }
    let board = match db::get_board(&st.pool).await {
        Ok(b) => b.and_then(|(b, _, _)| serde_json::from_value::<WatchBoard>(b).ok()),
        Err(e) => return internal(e, "earnings board"),
    };
    let Some(board) = board else {
        return Json(json!({ "earnings": null })).into_response();
    };
    let mut tx = match st.pool.begin().await {
        Ok(t) => t,
        Err(e) => return internal(e, "earnings"),
    };
    let today = Utc::now()
        .with_timezone(&chrono_tz::America::New_York)
        .date_naive();
    match sweep::earnings_section(&mut tx, &board, today).await {
        Ok(e) => Json(json!({ "earnings": e })).into_response(),
        Err(e) => internal(e, "earnings"),
    }
}
