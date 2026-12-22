//! `/briefs` routes (DECISIONS 22). Three sub-routers, one guard each, merged:
//! axum's `.layer()` covers only the routes registered before it (the
//! `ideas::router` pattern).
//!
//! - **Admin**: create and cancel. A brief asks for a registry write, which
//!   only the admin or the service may make (R-BL1); the service never
//!   creates its own work.
//! - **Service** (agent-runner's brief worker): claim, heartbeat, registered,
//!   result, fail. The worker reports the version it registered and what the
//!   run cost; core-api reads the verdict from its own promotion record.
//! - **Reads**: any authenticated session.

use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use chrono::{Duration, Utc};
use contracts::brief_ops::{
    check_new_brief, is_brief_id, refusal, run_error, BriefBudget, BriefCreated, BriefDetail,
    BriefList, BriefRunView, BriefView, NewBrief, RegistryVerdictView,
};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::json;

use super::config::BriefsConfig;
use super::db::{self, BriefDbError, BriefRow, Claim, Created, RunReport, RunRow};
use crate::auth::session::AuthedUser;
use crate::ideas::{guard, state::et_day_start};

#[derive(Clone)]
pub struct BriefsState {
    pub pool: sqlx::PgPool,
    pub cfg: Arc<BriefsConfig>,
    pub registry: Arc<contracts::registry::Registry>,
    /// The broker's asset facts: the shortable flag, for a brief that asks
    /// for shorts (SB-2), and the listing of a stock a brief follows
    /// (DECISIONS 23).
    pub assets: crate::risk::asset::AssetLookup,
    /// The followed set's cap, for a brief on a stock outside the registry.
    pub followed: Arc<crate::followed::config::FollowedConfig>,
}

pub fn router(st: BriefsState) -> Router {
    let admin = Router::new()
        .route("/briefs", post(create))
        .route("/briefs/{id}/cancel", post(cancel))
        .layer(axum::middleware::from_fn(
            crate::admin::guard::require_admin,
        ))
        .with_state(st.clone());

    let service = Router::new()
        .route("/briefs/claim", post(claim))
        .route("/briefs/{id}/heartbeat", post(heartbeat))
        .route("/briefs/{id}/registered", post(registered))
        .route("/briefs/{id}/result", post(result))
        .route("/briefs/{id}/fail", post(fail))
        .layer(axum::middleware::from_fn(guard::require_service))
        .with_state(st.clone());

    let reads = Router::new()
        .route("/briefs", get(list))
        .route("/briefs/budget", get(budget))
        .route("/briefs/{id}", get(get_one))
        .with_state(st);

    admin.merge(service).merge(reads)
}

fn err(code: StatusCode, error: &str, message: impl Into<String>) -> Response {
    (
        code,
        Json(json!({ "error": error, "message": message.into() })),
    )
        .into_response()
}

fn internal(e: impl std::fmt::Display, what: &str) -> Response {
    tracing::error!(error = %e, "{what} failed");
    err(
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal",
        "internal error",
    )
}

fn db_err(e: BriefDbError, what: &str) -> Response {
    match e {
        BriefDbError::NotFound => err(StatusCode::NOT_FOUND, "not_found", "brief not found"),
        BriefDbError::NotCurrentRun(r) => err(
            StatusCode::CONFLICT,
            "not_current_run",
            format!("run {r} is not this brief's current run"),
        ),
        BriefDbError::Invalid(i) => err(StatusCode::CONFLICT, "invalid_transition", i.to_string()),
        BriefDbError::Version(why) => err(StatusCode::UNPROCESSABLE_ENTITY, "version_refused", why),
        BriefDbError::Sql(e) => internal(e, what),
    }
}

fn not_found() -> Response {
    err(StatusCode::NOT_FOUND, "not_found", "brief not found")
}

// ---------- views ----------

fn view(
    b: &BriefRow,
    runs: &[RunRow],
    latest: Option<RegistryVerdictView>,
    max: i16,
    history: Option<&str>,
) -> BriefView {
    let now = Utc::now();
    let status = b.effective_status(now).to_string();
    let waiting_for = waiting_for(&status, history);
    BriefView {
        id: b.id.clone(),
        instrument_id: b.instrument_id.clone(),
        objective: b.objective.clone(),
        long_only: b.long_only,
        long_only_reason: b.long_only_reason.clone(),
        strategy_id: b.strategy_id.clone(),
        strategy_id_source: b.strategy_id_source.clone(),
        status,
        status_reason: b.status_reason.clone(),
        attempts: i32::from(b.attempts),
        max_attempts: i32::from(max),
        created_by: b.created_by.clone(),
        created_at: b.created_at.to_rfc3339(),
        finished_at: b.finished_at.map(|t| t.to_rfc3339()),
        cost_usd: runs.iter().map(|r| r.cost_usd).sum::<Decimal>().to_string(),
        runs: runs.len() as i64,
        latest,
        latest_brief_check: runs.iter().find_map(|r| r.brief_check.clone()),
        latest_error_class: runs.first().and_then(|r| r.error_class.clone()),
        cost_estimated: runs.iter().any(|r| r.cost_estimated),
        waiting_for,
    }
}

/// What holds a queued brief back from the worker: its followed equity's
/// history, until the loader has stored it (`history` is the equity's
/// `history_state`; `None` for a registry instrument). The claim applies the
/// same rule (`db::claim`), so this never says "waiting" for a brief the
/// worker could take.
fn waiting_for(status: &str, history: Option<&str>) -> Option<String> {
    let loading = history.is_some_and(|h| h != contracts::followed::history_state::LOADED);
    (status == "queued" && loading).then(|| contracts::brief_ops::waiting_for::HISTORY.to_string())
}

/// The followed equity's history state for `b`, or `None` for a registry
/// instrument.
async fn history_of(pool: &sqlx::PgPool, b: &BriefRow) -> Result<Option<String>, sqlx::Error> {
    Ok(crate::followed::db::get(pool, &b.instrument_id)
        .await?
        .map(|f| f.history_state))
}

fn models(v: Option<&serde_json::Value>) -> Vec<String> {
    v.and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|m| m.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn run_view(r: &RunRow, verdict: Option<RegistryVerdictView>, detail: bool) -> BriefRunView {
    BriefRunView {
        run_id: r.run_id,
        started_at: r.started_at.to_rfc3339(),
        finished_at: r.finished_at.map(|t| t.to_rfc3339()),
        outcome: r.outcome.clone(),
        run_cap_usd: r.run_cap_usd.to_string(),
        cost_usd: r.cost_usd.to_string(),
        cost_estimated: r.cost_estimated,
        tokens_in: r.tokens_in,
        tokens_out: r.tokens_out,
        models: models(r.models.as_ref()),
        strategy_version: r.strategy_version,
        error_class: r.error_class.clone(),
        brief_check: r.brief_check.clone(),
        transcript: if detail { r.transcript.clone() } else { None },
        verdict,
    }
}

/// The newest run with a registered version, and core-api's verdict on it.
async fn latest_verdict(
    pool: &sqlx::PgPool,
    runs: &[RunRow],
) -> Result<Option<RegistryVerdictView>, sqlx::Error> {
    let Some((s, v)) = runs
        .iter()
        .find_map(|r| r.strategy_id.clone().zip(r.strategy_version))
    else {
        return Ok(None);
    };
    db::registry_outcome(pool, &s, v).await
}

/// A brief's view as a mutation leaves it: its runs' figures and core-api's
/// verdict, read after the change so cost and runs are never shown as 0.
async fn fresh_view(st: &BriefsState, b: &BriefRow) -> Result<BriefView, sqlx::Error> {
    let runs = db::runs_of(&st.pool, &b.id, false).await?;
    let latest = latest_verdict(&st.pool, &runs).await?;
    let history = history_of(&st.pool, b).await?;
    Ok(view(
        b,
        &runs,
        latest,
        st.cfg.max_attempts,
        history.as_deref(),
    ))
}

fn retry(cfg: &BriefsConfig) -> db::Retry {
    db::Retry {
        max_attempts: cfg.max_attempts,
        requeue_for: Duration::hours(cfg.queued_max_age_hours.max(1)),
    }
}

// ---------- admin ----------

async fn create(
    State(st): State<BriefsState>,
    Extension(user): Extension<AuthedUser>,
    Json(req): Json<NewBrief>,
) -> Response {
    let mut checked = match check_new_brief(&st.registry, &req, &st.cfg.limits()) {
        Ok(c) => c,
        Err(r) => return err(StatusCode::UNPROCESSABLE_ENTITY, r.code, r.message),
    };
    // SB-2: shorts on an equity the broker will not short could never trade.
    // Only equities reach here unticked: crypto is long-only by contract.
    if !checked.long_only {
        let symbol = st
            .registry
            .instrument(&checked.instrument_id)
            .and_then(|inst| inst.venues.get("alpaca").map(|v| v.symbol.clone()));
        let shortable = match &symbol {
            Some(s) => st.assets.shortable(s).await,
            None => None,
        };
        let (long_only, reason) =
            super::shortable::side_rule(checked.long_only, checked.long_only_reason, shortable);
        if long_only {
            tracing::info!(instrument = %checked.instrument_id, "brief made long only: the broker will not short this equity");
        } else if shortable.is_none() {
            tracing::warn!(instrument = %checked.instrument_id, "brief asks for shorts and the broker's shortable flag could not be read; the operator's choice stands");
        }
        (checked.long_only, checked.long_only_reason) = (long_only, reason);
    }
    // DECISIONS 23: a stock outside the registry is followed with the brief.
    // Its listing is read before anything is written, outside every lock (a
    // broker call); an equity already followed is not asked about again.
    let follow = if checked.in_registry {
        None
    } else {
        match crate::followed::db::get(&st.pool, &checked.instrument_id).await {
            Ok(Some(_)) => {}
            Ok(None) => {
                let symbol = contracts::registry::equity_symbol_of_id(&checked.instrument_id)
                    .unwrap_or(&checked.instrument_id);
                if let Err(r) =
                    crate::followed::rules::listing_allows(symbol, st.assets.facts(symbol).await)
                {
                    tracing::info!(instrument = %checked.instrument_id, code = r.code, by = %user.username, "brief refused: its equity cannot be followed");
                    return err(r.status, r.code, r.message);
                }
            }
            Err(e) => return internal(e, "followed lookup"),
        }
        Some(db::BriefFollow {
            by: &user.username,
            cap: st.followed.cap,
        })
    };
    let (strategy_id, source) = match &checked.strategy_id {
        Some(s) => (s.clone(), "operator"),
        None => (
            promotion::lineage::lineage_id(&checked.instrument_id, &checked.objective, None),
            "derived",
        ),
    };
    let lim = db::CreateLimits {
        day_start: et_day_start(Utc::now()),
        daily_max: st.cfg.daily_max,
        max_open: st.cfg.max_open,
        expires_at: Utc::now() + Duration::hours(st.cfg.queued_max_age_hours.max(1)),
    };
    let created = db::create(
        &st.pool,
        &checked,
        &strategy_id,
        source,
        &user.username,
        &lim,
        follow,
    )
    .await;
    let ok = |code: StatusCode, id: String, existing: bool, long_only: bool, reason: &str| {
        (
            code,
            Json(BriefCreated {
                id,
                strategy_id: strategy_id.clone(),
                existing,
                long_only: Some(long_only),
                long_only_reason: Some(reason.to_string()),
            }),
        )
            .into_response()
    };
    match created {
        Ok(Created::New(id)) => {
            tracing::info!(id = %id, strategy_id = %strategy_id, instrument = %checked.instrument_id, by = %user.username, "strategy brief queued");
            ok(
                StatusCode::CREATED,
                id,
                false,
                checked.long_only,
                checked.long_only_reason,
            )
        }
        Ok(Created::Existing(b)) => {
            ok(StatusCode::OK, b.id, true, b.long_only, &b.long_only_reason)
        }
        Ok(Created::OtherBrief) => err(
            StatusCode::CONFLICT,
            refusal::LINEAGE_COLLISION,
            format!(
                "The lineage `{strategy_id}` already belongs to a different brief; name another."
            ),
        ),
        Ok(Created::NotABrief) => err(
            StatusCode::CONFLICT,
            refusal::LINEAGE_COLLISION,
            format!(
                "The lineage `{strategy_id}`, derived from this objective, already has versions \
                 no brief registered (a scheduled or hand-registered strategy). Name it to \
                 continue that lineage, or name another."
            ),
        ),
        Ok(Created::OtherInstrument) => err(
            StatusCode::CONFLICT,
            refusal::LINEAGE_INSTRUMENT_MISMATCH,
            format!("The lineage `{strategy_id}` already trades another instrument; name another."),
        ),
        Ok(Created::DailyLimit(n)) => err(
            StatusCode::TOO_MANY_REQUESTS,
            refusal::DAILY_LIMIT,
            format!(
                "{n} briefs were created today; the limit is {}.",
                st.cfg.daily_max
            ),
        ),
        Ok(Created::TooManyOpen(n)) => err(
            StatusCode::CONFLICT,
            refusal::TOO_MANY_OPEN,
            format!(
                "{n} briefs are queued or being authored; the limit is {}.",
                st.cfg.max_open
            ),
        ),
        Ok(Created::FollowCapReached(n)) => err(
            StatusCode::CONFLICT,
            contracts::followed::refusal::CAP_REACHED,
            format!(
                "{} is not followed yet, and {n} equities are followed: the cap is {}. Unfollow one first.",
                checked.instrument_id, st.followed.cap
            ),
        ),
        Err(e) => internal(e, "create brief"),
    }
}

async fn cancel(
    State(st): State<BriefsState>,
    Extension(user): Extension<AuthedUser>,
    Path(id): Path<String>,
) -> Response {
    if !is_brief_id(&id) {
        return not_found();
    }
    match db::cancel(&st.pool, &id, &user.username).await {
        Ok(b) => match fresh_view(&st, &b).await {
            Ok(v) => Json(json!({ "brief": v })).into_response(),
            Err(e) => internal(e, "brief view"),
        },
        Err(BriefDbError::Invalid(_)) => err(
            StatusCode::CONFLICT,
            "not_cancellable",
            "Only a queued brief can be cancelled; one being authored finishes within its run cap.",
        ),
        Err(e) => db_err(e, "cancel brief"),
    }
}

// ---------- service ----------

#[derive(Debug, Deserialize)]
struct ClaimReq {
    #[serde(with = "rust_decimal::serde::str")]
    run_cap_usd: Decimal,
}

async fn claim(State(st): State<BriefsState>, Json(req): Json<ClaimReq>) -> Response {
    if req.run_cap_usd <= Decimal::ZERO {
        return err(
            StatusCode::BAD_REQUEST,
            "bad_run_cap",
            "run_cap_usd must be positive",
        );
    }
    let day = et_day_start(Utc::now());
    match db::claim(
        &st.pool,
        req.run_cap_usd,
        st.cfg.daily_cost_cap_usd,
        day,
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
            metrics::counter!("briefs_claim_refused_budget_total").increment(1);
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
        Ok(Claim::Work {
            brief,
            run_id,
            remaining,
        }) => Json(json!({
            "claimed": {
                "run_id": run_id,
                "brief": {
                    "id": brief.id,
                    "instrument_id": brief.instrument_id,
                    "objective": brief.objective,
                    "long_only": brief.long_only,
                    "strategy_id": brief.strategy_id,
                },
            },
            "remaining_usd": remaining.to_string(),
        }))
        .into_response(),
        Err(e) => db_err(e, "claim brief"),
    }
}

#[derive(Debug, Deserialize)]
struct RunRef {
    run_id: i64,
}

async fn heartbeat(
    State(st): State<BriefsState>,
    Path(id): Path<String>,
    Json(req): Json<RunRef>,
) -> Response {
    if !is_brief_id(&id) {
        return not_found();
    }
    match db::heartbeat(&st.pool, &id, req.run_id, st.cfg.lease_secs).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => err(
            StatusCode::CONFLICT,
            "not_current_run",
            "the run no longer holds this brief",
        ),
        Err(e) => internal(e, "heartbeat"),
    }
}

#[derive(Debug, Deserialize)]
struct RegisteredReq {
    run_id: i64,
    strategy_id: String,
    version: i32,
}

async fn registered(
    State(st): State<BriefsState>,
    Path(id): Path<String>,
    Json(req): Json<RegisteredReq>,
) -> Response {
    if !is_brief_id(&id) {
        return not_found();
    }
    match db::attach_version(
        &st.pool,
        &id,
        req.run_id,
        &req.strategy_id,
        req.version,
        st.cfg.lease_secs,
    )
    .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => db_err(e, "attach version"),
    }
}

/// What a worker reports about a run.
#[derive(Debug, Deserialize)]
struct RunIn {
    run_id: i64,
    #[serde(with = "rust_decimal::serde::str")]
    cost_usd: Decimal,
    #[serde(default)]
    tokens_in: Option<i64>,
    #[serde(default)]
    tokens_out: Option<i64>,
    #[serde(default)]
    models: Option<serde_json::Value>,
    #[serde(default)]
    transcript: Option<serde_json::Value>,
    #[serde(default)]
    fingerprint: Option<contracts::run_fingerprint::RunFingerprint>,
}

fn report(st: &BriefsState, run: &RunIn) -> Option<RunReport> {
    if run.cost_usd < Decimal::ZERO {
        return None;
    }
    // A transcript over the cap is dropped, not cut: a cut JSON document is
    // not one.
    let transcript = run
        .transcript
        .clone()
        .filter(|t| t.to_string().len() <= st.cfg.transcript_max_bytes);
    Some(RunReport {
        cost_usd: run.cost_usd,
        tokens_in: run.tokens_in,
        tokens_out: run.tokens_out,
        models: run.models.clone(),
        transcript,
        fingerprint: run.fingerprint.clone(),
        ..Default::default()
    })
}

fn negative_cost() -> Response {
    err(
        StatusCode::BAD_REQUEST,
        "bad_cost",
        "cost_usd must not be negative",
    )
}

#[derive(Debug, Deserialize)]
struct ResultReq {
    run: RunIn,
    strategy_id: String,
    version: i32,
    #[serde(default)]
    runner_verdict: Option<String>,
}

async fn result(
    State(st): State<BriefsState>,
    Path(id): Path<String>,
    Json(req): Json<ResultReq>,
) -> Response {
    if !is_brief_id(&id) {
        return not_found();
    }
    let Some(mut rep) = report(&st, &req.run) else {
        return negative_cost();
    };
    rep.runner_verdict = req
        .runner_verdict
        .as_deref()
        .map(str::to_ascii_lowercase)
        .filter(|v| v == "pass" || v == "fail");
    match db::report_result(
        &st.pool,
        &id,
        req.run.run_id,
        &req.strategy_id,
        req.version,
        &rep,
    )
    .await
    {
        Ok((b, verdict)) => {
            if let (Some(v), Some(r)) = (&verdict, &rep.runner_verdict) {
                let core = v.verdict.as_deref().map(str::to_ascii_lowercase);
                if core.as_deref() != Some(r.as_str()) {
                    tracing::warn!(id = %id, runner = %r, core = ?v.verdict, "brief worker's verdict differs from core-api's; core-api's stands");
                }
            }
            match fresh_view(&st, &b).await {
                Ok(v) => Json(json!({ "brief": v, "verdict": verdict })).into_response(),
                Err(e) => internal(e, "brief view"),
            }
        }
        Err(e) => db_err(e, "brief result"),
    }
}

#[derive(Debug, Deserialize)]
struct FailReq {
    run: RunIn,
    reason: String,
    #[serde(default)]
    error_class: Option<String>,
    #[serde(default)]
    retryable: bool,
    #[serde(default)]
    budget: bool,
    /// The version the run registered, when it did: core-api may never have
    /// heard `/registered`, and a registered brief is never authored again.
    #[serde(default)]
    strategy_id: Option<String>,
    #[serde(default)]
    version: Option<i32>,
}

async fn fail(
    State(st): State<BriefsState>,
    Path(id): Path<String>,
    Json(req): Json<FailReq>,
) -> Response {
    if !is_brief_id(&id) {
        return not_found();
    }
    let Some(mut rep) = report(&st, &req.run) else {
        return negative_cost();
    };
    rep.error = Some(req.reason.chars().take(500).collect());
    rep.error_class = Some(
        req.error_class
            .as_deref()
            .filter(|c| run_error::ALL.contains(c))
            .unwrap_or(run_error::OTHER)
            .to_string(),
    );
    // Only a version of this brief's own lineage is taken from the worker;
    // `report_fail` checks it like any other.
    let reported = match (&req.strategy_id, req.version) {
        (Some(_), Some(v)) => Some(v),
        _ => None,
    };
    let lineage_ok = match (db::get(&st.pool, &id).await, &req.strategy_id) {
        (Ok(Some(b)), Some(s)) => &b.strategy_id == s,
        _ => true,
    };
    match db::report_fail(
        &st.pool,
        &id,
        req.run.run_id,
        req.budget,
        req.retryable,
        retry(&st.cfg),
        reported.filter(|_| lineage_ok),
        &rep,
    )
    .await
    {
        Ok(b) => match fresh_view(&st, &b).await {
            Ok(v) => Json(json!({ "brief": v })).into_response(),
            Err(e) => internal(e, "brief view"),
        },
        Err(e) => db_err(e, "brief fail"),
    }
}

// ---------- reads ----------

#[derive(Debug, Deserialize)]
struct ListQ {
    status: Option<String>,
    limit: Option<i64>,
}

async fn list(State(st): State<BriefsState>, Query(q): Query<ListQ>) -> Response {
    let filter = match q.status.as_deref() {
        None | Some("") | Some("all") => "all",
        Some("open") => "open",
        Some("terminal") => "terminal",
        Some(_) => {
            return err(
                StatusCode::BAD_REQUEST,
                "bad_status",
                "status is open, terminal or all",
            )
        }
    };
    let limit = q
        .limit
        .unwrap_or(st.cfg.list_default_limit)
        .clamp(1, st.cfg.list_max_limit.max(1));
    let rows = match db::list(&st.pool, filter, limit).await {
        Ok(r) => r,
        Err(e) => return internal(e, "list briefs"),
    };
    // One read of the (capped) followed set for the whole page.
    let histories = match crate::followed::db::states(&st.pool).await {
        Ok(h) => h,
        Err(e) => return internal(e, "followed states"),
    };
    let mut briefs = Vec::with_capacity(rows.len());
    for b in rows {
        let runs = match db::runs_of(&st.pool, &b.id, false).await {
            Ok(r) => r,
            Err(e) => return internal(e, "brief runs"),
        };
        let latest = match latest_verdict(&st.pool, &runs).await {
            Ok(v) => v,
            Err(e) => return internal(e, "brief verdict"),
        };
        let history = histories.get(&b.instrument_id).map(String::as_str);
        briefs.push(view(&b, &runs, latest, st.cfg.max_attempts, history));
    }
    Json(BriefList { briefs }).into_response()
}

async fn get_one(State(st): State<BriefsState>, Path(id): Path<String>) -> Response {
    if !is_brief_id(&id) {
        return not_found();
    }
    let b = match db::get(&st.pool, &id).await {
        Ok(Some(b)) => b,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "get brief"),
    };
    let runs = match db::runs_of(&st.pool, &id, true).await {
        Ok(r) => r,
        Err(e) => return internal(e, "brief runs"),
    };
    let mut views = Vec::with_capacity(runs.len());
    for r in &runs {
        let verdict = match r.strategy_id.clone().zip(r.strategy_version) {
            Some((s, v)) => match db::registry_outcome(&st.pool, &s, v).await {
                Ok(v) => v,
                Err(e) => return internal(e, "run verdict"),
            },
            None => None,
        };
        views.push(run_view(r, verdict, true));
    }
    let latest = views.iter().find_map(|r| r.verdict.clone());
    let history = match history_of(&st.pool, &b).await {
        Ok(h) => h,
        Err(e) => return internal(e, "followed lookup"),
    };
    Json(BriefDetail {
        brief: view(&b, &runs, latest, st.cfg.max_attempts, history.as_deref()),
        runs: views,
    })
    .into_response()
}

async fn budget(State(st): State<BriefsState>) -> Response {
    let day = et_day_start(Utc::now());
    let (spent, reserved) = match db::spend_and_reserved(&st.pool, day).await {
        Ok(v) => v,
        Err(e) => return internal(e, "brief spend"),
    };
    let today = match db::count_created_since(&st.pool, day).await {
        Ok(n) => n,
        Err(e) => return internal(e, "count briefs"),
    };
    let open = match db::count_open(&st.pool).await {
        Ok(n) => n,
        Err(e) => return internal(e, "count open briefs"),
    };
    let cap = st.cfg.daily_cost_cap_usd;
    Json(BriefBudget {
        day_start: day.to_rfc3339(),
        spent_usd: spent.to_string(),
        reserved_usd: reserved.to_string(),
        cap_usd: cap.to_string(),
        remaining_usd: (cap - spent - reserved).max(Decimal::ZERO).to_string(),
        briefs_today: today,
        daily_max: st.cfg.daily_max,
        open,
        max_open: st.cfg.max_open,
        objective_min_chars: st.cfg.objective_min_chars as i64,
        objective_max_chars: st.cfg.objective_max_chars as i64,
    })
    .into_response()
}
