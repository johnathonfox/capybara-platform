//! `/ideas` routes. Three sub-routers, one guard each, merged — axum's
//! `.layer()` covers only the routes registered before it, so a single
//! router would gate everything alike (same reasoning as
//! `strategy_registry::router`).
use std::collections::BTreeMap;
use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Extension, Json, Router,
};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use contracts::idea_ops::drop_reason;

use super::config::IdeasConfig;
use super::db::{self, IdeaDbError, IdeaRow, RunReport};
use super::gate::{self, earnings_clear_days, ContextFacts, GateOutcome};
use super::guard;
use super::state::{self, Event, IdeaStatus};
use crate::auth::session::AuthedUser;

#[derive(Clone)]
pub struct IdeasState {
    pub pool: sqlx::PgPool,
    pub cfg: Arc<IdeasConfig>,
}

pub fn router(st: IdeasState) -> Router {
    let human = Router::new()
        .route("/ideas/analyze", post(analyze))
        .route("/ideas/{id}/dismiss", post(dismiss))
        .route("/ideas/{id}/loaded", post(loaded))
        .layer(axum::middleware::from_fn(guard::require_human))
        .with_state(st.clone());

    let service = Router::new()
        .route("/ideas/candidates", post(candidates))
        .route("/ideas/context/claim", post(claim_context))
        .route("/ideas/{id}/context", put(store_context))
        .route("/ideas/macro/{date}", put(store_macro))
        .route("/ideas/claim", post(claim_analysis))
        .route("/ideas/{id}/result", post(result))
        .route("/ideas/{id}/fail", post(fail))
        .layer(axum::middleware::from_fn(guard::require_service))
        .with_state(st.clone());

    // Human only, like the status pass-throughs (`ideas::status`): no service
    // needs the run log, and every service-token holder is one principal.
    let human_reads = Router::new()
        .route("/ideas/runs", get(runs))
        .layer(axum::middleware::from_fn(guard::require_human))
        .with_state(st.clone());

    let reads = Router::new()
        .route("/ideas", get(list))
        .route("/ideas/budget", get(budget))
        .route("/ideas/scans/latest", get(latest_scan))
        .route("/ideas/{id}", get(get_one))
        .route("/ideas/{id}/orders", get(idea_orders))
        .with_state(st);

    human.merge(service).merge(human_reads).merge(reads)
}

fn err(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({ "error": msg.into() }))).into_response()
}

fn internal(e: impl std::fmt::Display, what: &str) -> Response {
    tracing::error!(error = %e, "{what} failed");
    err(StatusCode::INTERNAL_SERVER_ERROR, "internal")
}

fn db_err(e: IdeaDbError, what: &str) -> Response {
    match e {
        IdeaDbError::NotFound => err(StatusCode::NOT_FOUND, "idea not found"),
        IdeaDbError::Invalid(i) => err(StatusCode::CONFLICT, i.to_string()),
        IdeaDbError::UnknownRun(r) => err(StatusCode::CONFLICT, format!("unknown run {r}")),
        IdeaDbError::Sql(e) => internal(e, what),
    }
}

/// An idea as the API shows it: with the status a reader should believe.
#[derive(Serialize)]
struct IdeaView<'a> {
    #[serde(flatten)]
    row: &'a IdeaRow,
    effective_status: IdeaStatus,
}

fn view(row: &IdeaRow) -> IdeaView<'_> {
    IdeaView {
        row,
        effective_status: state::effective_status(row.status, row.expires_at, Utc::now()),
    }
}

/// Uppercase and trim; accept `NVDA.US` as `NVDA`, since that is how the
/// rest of the platform writes equity ids.
fn normalize_symbol(raw: &str) -> Option<String> {
    let s = raw.trim().to_ascii_uppercase();
    let s = contracts::registry::equity_symbol_of_id(&s)
        .map(str::to_string)
        .unwrap_or(s);
    contracts::registry::is_equity_symbol(&s).then_some(s)
}

/// Whether the account holds `symbol`, per the OMS ledger.
async fn held(pool: &sqlx::PgPool, symbol: &str) -> Result<bool, sqlx::Error> {
    let Some(id) = contracts::registry::synthetic_equity_id(symbol) else {
        return Ok(false);
    };
    Ok(crate::submit::db::net_position(pool, &id).await? != Decimal::ZERO)
}

// ---------- operator ----------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AnalyzeReq {
    symbol: String,
    #[serde(default)]
    allow_held: bool,
}

async fn analyze(
    State(st): State<IdeasState>,
    Extension(user): Extension<AuthedUser>,
    Json(req): Json<AnalyzeReq>,
) -> Response {
    let Some(symbol) = normalize_symbol(&req.symbol) else {
        return err(StatusCode::UNPROCESSABLE_ENTITY, "not a US equity symbol");
    };
    // An existing open idea is returned before any cap is spent. A scan idea
    // not yet analysed becomes the operator's request, so the daily scan's
    // pause no longer holds it (DECISIONS 26), paused or not.
    match db::open_idea_for(&st.pool, &symbol).await {
        Ok(Some(id)) => {
            match db::request_scan_idea(&st.pool, &id, &user.username).await {
                Ok(true) => {
                    tracing::info!(id = %id, symbol, by = %user.username, "scan idea requested")
                }
                Ok(false) => {}
                Err(e) => return internal(e, "request_scan_idea"),
            }
            return Json(json!({ "id": id, "existing": true })).into_response();
        }
        Ok(None) => {}
        Err(e) => return internal(e, "open_idea_for"),
    }
    let now = Utc::now();
    match db::count_adhoc_since(&st.pool, state::et_day_start(now)).await {
        Ok(n) if n >= st.cfg.adhoc_daily_max => {
            return err(
                StatusCode::TOO_MANY_REQUESTS,
                format!(
                    "{n} analyses requested today; the limit is {}",
                    st.cfg.adhoc_daily_max
                ),
            )
        }
        Ok(_) => {}
        Err(e) => return internal(e, "count_adhoc_since"),
    }
    if !req.allow_held {
        match held(&st.pool, &symbol).await {
            Ok(true) => {
                return err(
                    StatusCode::CONFLICT,
                    "you already hold this symbol; send allow_held to analyze it anyway",
                )
            }
            Ok(false) => {}
            Err(e) => return internal(e, "held"),
        }
    }
    let expires = now + Duration::hours(st.cfg.pending_max_age_hours);
    match db::insert_adhoc(&st.pool, &symbol, &user.username, expires).await {
        Ok((id, created)) => (
            if created {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            },
            Json(json!({ "id": id, "existing": !created })),
        )
            .into_response(),
        Err(e) => internal(e, "insert_adhoc"),
    }
}

async fn operator(st: &IdeasState, id: &str, event: Event) -> Response {
    if !db::is_idea_id(id) {
        return err(StatusCode::NOT_FOUND, "idea not found");
    }
    match db::operator_event(&st.pool, id, event, st.cfg.max_attempts).await {
        Ok(row) => Json(json!({ "id": row.id, "status": row.status })).into_response(),
        Err(e) => db_err(e, "operator_event"),
    }
}

async fn dismiss(State(st): State<IdeasState>, Path(id): Path<String>) -> Response {
    operator(&st, &id, Event::Dismiss).await
}

/// Audit only: the operator opened this idea in the ticket. It changes
/// nothing about any order.
async fn loaded(State(st): State<IdeasState>, Path(id): Path<String>) -> Response {
    operator(&st, &id, Event::Load).await
}

// ---------- reads ----------

#[derive(Deserialize)]
struct ListQ {
    status: Option<String>,
    limit: Option<i64>,
}

async fn list(State(st): State<IdeasState>, Query(q): Query<ListQ>) -> Response {
    let status = match q.status.as_deref() {
        None | Some("") | Some("all") => None,
        Some(s) => match IdeaStatus::parse(s) {
            Some(s) => Some(s),
            None => return err(StatusCode::BAD_REQUEST, "unknown status"),
        },
    };
    let limit = q
        .limit
        .unwrap_or(st.cfg.list_default_limit)
        .clamp(1, st.cfg.list_max_limit);
    match db::list(&st.pool, status, limit).await {
        Ok(rows) => {
            let ideas: Vec<_> = rows.iter().map(view).collect();
            Json(json!({ "ideas": ideas })).into_response()
        }
        Err(e) => internal(e, "list ideas"),
    }
}

#[derive(Debug, Deserialize)]
struct RunsQ {
    limit: Option<i64>,
    since: Option<String>,
    /// New York days back, today included; ignored when `since` is given.
    days: Option<i64>,
}

/// The start of a run-log window: `since` (RFC3339) when given, else the
/// start of the New York day `days - 1` (default `default_days - 1`) days
/// ago; never earlier than `max_days` New York days back. `Err` for a
/// `since` that does not parse.
fn runs_since(
    now: DateTime<Utc>,
    since: Option<&str>,
    days: Option<i64>,
    default_days: i64,
    max_days: i64,
) -> Result<DateTime<Utc>, ()> {
    let today = now
        .with_timezone(&chrono_tz::America::New_York)
        .date_naive();
    // On calendar dates: 24 hours before a New York midnight is not one when
    // the clocks change in between.
    let days_back = |n: i64| {
        let day = today - chrono::Days::new((n.clamp(1, 3_650) - 1) as u64);
        state::et_date_start(day).unwrap_or_else(|| state::et_day_start(now))
    };
    let asked = match since.map(str::trim) {
        None | Some("") => days_back(days.unwrap_or(default_days)),
        Some(s) => DateTime::parse_from_rfc3339(s)
            .map_err(|_| ())?
            .with_timezone(&Utc),
    };
    Ok(asked.max(days_back(max_days)))
}

fn run_models(v: Option<&serde_json::Value>) -> Vec<String> {
    v.and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|m| m.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Committee runs across every idea (UI gap #76), newest first, with totals
/// and per-New-York-day spend over the whole window. A run's error appears
/// only as a class (`contracts::idea_ops::classify_run_error`).
async fn runs(State(st): State<IdeasState>, Query(q): Query<RunsQ>) -> Response {
    use contracts::idea_ops::{
        classify_run_error, IdeaRunDay, IdeaRunRow, IdeaRunTotals, IdeaRunsPage,
    };
    let Ok(since) = runs_since(
        Utc::now(),
        q.since.as_deref(),
        q.days,
        st.cfg.runs_default_days,
        st.cfg.runs_max_days,
    ) else {
        return err(StatusCode::BAD_REQUEST, "since must be an RFC3339 time");
    };
    let limit = q
        .limit
        .unwrap_or(st.cfg.runs_default_limit)
        .clamp(1, st.cfg.runs_max_limit.max(1));
    let (rows, has_more) = match db::runs_window(&st.pool, since, limit).await {
        Ok(r) => r,
        Err(e) => return internal(e, "run log"),
    };
    let by_outcome = match db::runs_by_outcome(&st.pool, since).await {
        Ok(r) => r,
        Err(e) => return internal(e, "run totals"),
    };
    let by_day = match db::runs_by_et_day(&st.pool, since).await {
        Ok(r) => r,
        Err(e) => return internal(e, "run days"),
    };
    let mut totals = IdeaRunTotals::default();
    let mut cost = Decimal::ZERO;
    for (outcome, n, c, tin, tout) in by_outcome {
        totals.runs += n;
        cost += c;
        totals.tokens_in += tin;
        totals.tokens_out += tout;
        match outcome {
            Some(o) => *totals.by_outcome.entry(o).or_default() += n,
            None => totals.open += n,
        }
    }
    totals.cost_usd = cost.to_string();
    let page = IdeaRunsPage {
        since: since.to_rfc3339(),
        limit: u32::try_from(limit).unwrap_or(u32::MAX),
        has_more,
        runs: rows
            .iter()
            .map(|r| IdeaRunRow {
                run_id: r.run_id,
                idea_id: r.idea_id.clone(),
                symbol: r.symbol.clone(),
                origin: Some(r.origin.clone()),
                started_at: r.started_at.to_rfc3339(),
                finished_at: r.finished_at.map(|t| t.to_rfc3339()),
                outcome: r.outcome.clone(),
                error_class: classify_run_error(r.outcome.as_deref(), r.error.as_deref())
                    .map(str::to_string),
                cost_usd: r.cost_usd.to_string(),
                tokens_in: r.tokens_in,
                tokens_out: r.tokens_out,
                models: run_models(r.models.as_ref()),
            })
            .collect(),
        totals,
        by_day: by_day
            .into_iter()
            .map(|(d, n, c)| IdeaRunDay {
                day_et: d.to_string(),
                runs: n,
                cost_usd: c.to_string(),
            })
            .collect(),
    };
    Json(page).into_response()
}

/// The newest attempts to place an order from this idea (gap #13), whether
/// or not the broker saw them. Pool-only, so it answers on a disarmed host,
/// and an unknown idea is `[]`: the attempts are the question, not the idea.
async fn idea_orders(State(st): State<IdeasState>, Path(id): Path<String>) -> Response {
    if !db::is_idea_id(&id) {
        return err(StatusCode::NOT_FOUND, "idea not found");
    }
    match crate::submit::orders::fetch_idea_orders(&st.pool, &id, IDEA_ORDERS_LIMIT).await {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => internal(e, "idea orders"),
    }
}

/// What the idea screen shows of the data the agents read (operator
/// 2026-10-22: news, technical indicators and a chart while a stock is
/// analyzed): idea-scout's screener signals, the snapshot (latest trade,
/// quote and session), the daily bars and the news items, each as idea-scout
/// stored it. The profile, the asset record and anything else stay out.
///
/// The news is third-party text (`news_untrusted`). The UI renders it as
/// text nodes only and links only an http(s) URL; no model reads it from
/// here.
fn market_view(payload: &serde_json::Value) -> serde_json::Value {
    json!({
        "signals": payload.get("signals"),
        "snapshot": payload.get("snapshot"),
        "daily_bars": payload.get("daily_bars"),
        "news": payload.get("news_untrusted"),
    })
}

/// An idea is loaded into the ticket by hand: fifty attempts is far past
/// any real one.
const IDEA_ORDERS_LIMIT: i64 = 50;

async fn get_one(State(st): State<IdeasState>, Path(id): Path<String>) -> Response {
    if !db::is_idea_id(&id) {
        return err(StatusCode::NOT_FOUND, "idea not found");
    }
    let row = match db::get(&st.pool, &id).await {
        Ok(Some(r)) => r,
        Ok(None) => return err(StatusCode::NOT_FOUND, "idea not found"),
        Err(e) => return internal(e, "get idea"),
    };
    let context = match db::latest_context(&st.pool, &id).await {
        Ok(c) => c,
        Err(e) => return internal(e, "latest_context"),
    };
    let runs = match db::runs(&st.pool, &id).await {
        Ok(r) => r,
        Err(e) => return internal(e, "runs"),
    };
    // The facts, the per-source status and the market view, never the raw
    // payload.
    let context = context.map(|c| {
        json!({
            "context_id": c.context_id,
            "gathered_at": c.gathered_at,
            "as_of_session": c.as_of_session,
            "reference_px": c.reference_px,
            "shortable": c.shortable,
            "atr14": c.atr14,
            "earnings_in_days": c.earnings_in_days,
            "earnings_reported_days_ago": c.earnings_reported_days_ago,
            // Figures and vendor label counts only; no article text.
            "last_earnings": c.payload["earnings"]["last_reported"].clone(),
            "source_status": c.source_status,
            "market": market_view(&c.payload),
        })
    });
    Json(json!({ "idea": view(&row), "context": context, "runs": runs })).into_response()
}

/// The latest post-close scan and how its ideas stand, so the Ideas screen
/// can say "the scan ran and rejected everything" rather than look empty.
async fn latest_scan(State(st): State<IdeasState>) -> Response {
    match db::latest_scan(&st.pool).await {
        Ok(scan) => Json(json!({ "scan": scan })).into_response(),
        Err(e) => internal(e, "latest_scan"),
    }
}

async fn budget(State(st): State<IdeasState>) -> Response {
    let now = Utc::now();
    let since = state::et_day_start(now);
    let spent = match db::spend_since(&st.pool, since).await {
        Ok(s) => s,
        Err(e) => return internal(e, "spend_since"),
    };
    let adhoc = match db::count_adhoc_since(&st.pool, since).await {
        Ok(n) => n,
        Err(e) => return internal(e, "count_adhoc_since"),
    };
    let cap = st.cfg.daily_cost_cap_usd;
    Json(json!({
        "day_start": since,
        "spent_usd": spent,
        "cap_usd": cap,
        "remaining_usd": (cap - spent).max(Decimal::ZERO),
        "adhoc_today": adhoc,
        "adhoc_max": st.cfg.adhoc_daily_max,
    }))
    .into_response()
}

// ---------- idea-scout ----------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CandidateIn {
    symbol: String,
    direction_hint: Option<String>,
    rank_score: Option<Decimal>,
    rank_facts: Option<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CandidatesReq {
    scan_date: NaiveDate,
    universe: Option<i32>,
    ranked: Option<i32>,
    candidates: Vec<CandidateIn>,
    /// The scout's own drop counts by reason, recorded with the scan.
    #[serde(default)]
    dropped: BTreeMap<String, i64>,
}

/// `POST /ideas/candidates`'s refusal while an admin has paused the daily
/// scan (DECISIONS 26).
pub const SCAN_PAUSED: &str = contracts::admin_settings::refusal::SCAN_PAUSED;

async fn candidates(State(st): State<IdeasState>, Json(req): Json<CandidatesReq>) -> Response {
    // Read once: a pause set mid-request lets this batch through, and the
    // claims hold its ideas. Paused, nothing is inserted and the scan is not
    // recorded, so an unpause later the same day does not read as "already
    // ran today".
    match crate::settings::db::daily_scan_paused(&st.pool).await {
        Ok(true) => {
            tracing::info!(
                scan_date = %req.scan_date,
                candidates = req.candidates.len(),
                "scan candidates refused: the daily idea scan is paused"
            );
            return err(StatusCode::CONFLICT, SCAN_PAUSED);
        }
        Ok(false) => {}
        Err(e) => return internal(e, "daily scan setting"),
    }
    let now = Utc::now();
    let cooldown_since = now - Duration::hours(st.cfg.cooldown_hours);
    let expires = now + Duration::hours(st.cfg.pending_max_age_hours);
    let mut inserted = Vec::new();
    let mut dropped: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut skip = |reason: &str, sym: &str| {
        dropped
            .entry(reason.to_string())
            .or_default()
            .push(sym.to_string());
    };
    for c in &req.candidates {
        let Some(symbol) = normalize_symbol(&c.symbol) else {
            skip(drop_reason::MALFORMED_SYMBOL, &c.symbol);
            continue;
        };
        let hint = match c.direction_hint.as_deref() {
            None => None,
            Some(h) if gate::parse_direction(h).is_some() => Some(h),
            Some(_) => {
                skip(drop_reason::MALFORMED_DIRECTION, &symbol);
                continue;
            }
        };
        match held(&st.pool, &symbol).await {
            Ok(true) => {
                skip(drop_reason::HELD, &symbol);
                continue;
            }
            Ok(false) => {}
            // Unknown is not "not held": a scan must not queue a name the
            // account may already be in.
            Err(e) => {
                tracing::warn!(error = %e, symbol, "held check failed; dropping candidate");
                skip(drop_reason::HELD_UNKNOWN, &symbol);
                continue;
            }
        }
        match db::recently_closed(&st.pool, &symbol, cooldown_since).await {
            Ok(true) => {
                skip(drop_reason::COOLDOWN, &symbol);
                continue;
            }
            Ok(false) => {}
            Err(e) => return internal(e, "recently_closed"),
        }
        let nc = db::NewCandidate {
            symbol: &symbol,
            scan_date: req.scan_date,
            direction_hint: hint,
            rank_score: c.rank_score,
            rank_facts: c.rank_facts.as_ref(),
            expires_at: expires,
        };
        match db::insert_candidate(&st.pool, &nc).await {
            Ok(Some(id)) => inserted.push(json!({ "symbol": symbol, "id": id })),
            Ok(None) => skip(drop_reason::ALREADY_OPEN, &symbol),
            Err(e) => return internal(e, "insert_candidate"),
        }
    }
    let mut counts: BTreeMap<String, i64> = req.dropped.clone();
    for (reason, syms) in &dropped {
        *counts.entry(reason.clone()).or_default() += syms.len() as i64;
    }
    let counts = json!(counts);
    if let Err(e) = db::record_scan(
        &st.pool,
        req.scan_date,
        req.universe,
        req.ranked,
        inserted.len() as i32,
        &counts,
    )
    .await
    {
        return internal(e, "record_scan");
    }
    Json(json!({ "inserted": inserted, "dropped": dropped })).into_response()
}

#[derive(Deserialize)]
struct ClaimQ {
    limit: Option<i64>,
}

async fn claim_context(State(st): State<IdeasState>, Query(q): Query<ClaimQ>) -> Response {
    let limit = q.limit.unwrap_or(5).clamp(1, 20);
    match db::claim_context(&st.pool, limit, st.cfg.context_lease_secs).await {
        Ok(rows) => {
            let ideas: Vec<_> = rows.iter().map(view).collect();
            Json(json!({ "ideas": ideas })).into_response()
        }
        Err(e) => internal(e, "claim_context"),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FactsIn {
    reference_px: Option<Decimal>,
    shortable: Option<bool>,
    atr14: Option<Decimal>,
    earnings_in_days: Option<i32>,
    /// Sent by idea-scout only when a report is out inside its lookback.
    #[serde(default)]
    earnings_reported_days_ago: Option<i32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextReq {
    as_of_session: NaiveDate,
    facts: FactsIn,
    payload: serde_json::Value,
    source_status: serde_json::Value,
}

async fn store_context(
    State(st): State<IdeasState>,
    Path(id): Path<String>,
    Json(req): Json<ContextReq>,
) -> Response {
    if !db::is_idea_id(&id) {
        return err(StatusCode::NOT_FOUND, "idea not found");
    }
    let bytes = req.payload.to_string();
    if bytes.len() > st.cfg.max_context_bytes {
        return err(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "context payload is {} bytes; the limit is {}",
                bytes.len(),
                st.cfg.max_context_bytes
            ),
        );
    }
    if req.facts.reference_px.is_some_and(|p| p <= Decimal::ZERO) {
        return err(
            StatusCode::UNPROCESSABLE_ENTITY,
            "reference_px must be positive",
        );
    }
    let facts = ContextFacts {
        reference_px: req.facts.reference_px,
        shortable: req.facts.shortable,
        atr14: req.facts.atr14,
        earnings_in_days: req.facts.earnings_in_days,
        earnings_reported_days_ago: req.facts.earnings_reported_days_ago,
        earnings_clear_days: earnings_clear_days(&req.payload),
    };
    let sha = hex(&Sha256::digest(bytes.as_bytes()));
    let nc = db::NewContext {
        as_of_session: req.as_of_session,
        facts: &facts,
        payload: &req.payload,
        source_status: &req.source_status,
        payload_sha256: &sha,
    };
    match db::store_context(&st.pool, &id, &nc, st.cfg.max_attempts).await {
        Ok(context_id) => {
            Json(json!({ "id": id, "context_id": context_id, "status": "ready" })).into_response()
        }
        Err(e) => db_err(e, "store_context"),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MacroReq {
    payload: serde_json::Value,
    source_status: serde_json::Value,
}

async fn store_macro(
    State(st): State<IdeasState>,
    Path(date): Path<NaiveDate>,
    Json(req): Json<MacroReq>,
) -> Response {
    if req.payload.to_string().len() > st.cfg.max_context_bytes {
        return err(StatusCode::PAYLOAD_TOO_LARGE, "macro payload too large");
    }
    match db::upsert_macro(&st.pool, date, &req.payload, &req.source_status).await {
        Ok(()) => Json(json!({ "session_date": date })).into_response(),
        Err(e) => internal(e, "upsert_macro"),
    }
}

// ---------- agent-runner ----------

async fn claim_analysis(State(st): State<IdeasState>) -> Response {
    let since = state::et_day_start(Utc::now());
    let spent = match db::spend_since(&st.pool, since).await {
        Ok(s) => s,
        Err(e) => return internal(e, "spend_since"),
    };
    let cap = st.cfg.daily_cost_cap_usd;
    if spent >= cap {
        metrics::counter!("ideas_claim_refused_budget_total").increment(1);
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": "budget_exhausted", "spent_usd": spent, "cap_usd": cap })),
        )
            .into_response();
    }
    match db::claim_analysis(&st.pool, st.cfg.analyze_lease_secs, st.cfg.max_attempts).await {
        Ok(Some(claimed)) => Json(json!({
            "claimed": claimed,
            "remaining_usd": cap - spent,
        }))
        .into_response(),
        Ok(None) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => db_err(e, "claim_analysis"),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunIn {
    run_id: i64,
    cost_usd: Decimal,
    tokens_in: Option<i64>,
    tokens_out: Option<i64>,
    models: Option<serde_json::Value>,
    transcript: Option<serde_json::Value>,
    #[serde(default)]
    fingerprint: Option<contracts::run_fingerprint::RunFingerprint>,
    /// The runner's own gate report, kept for comparison. Never trusted.
    runner_gate: Option<serde_json::Value>,
}

impl RunIn {
    /// `None` when the reported cost is negative, which no real run can be.
    fn report(&self, error: Option<String>) -> Option<RunReport> {
        if self.cost_usd < Decimal::ZERO {
            return None;
        }
        Some(RunReport {
            cost_usd: self.cost_usd,
            tokens_in: self.tokens_in,
            tokens_out: self.tokens_out,
            models: self.models.clone(),
            transcript: self.transcript.clone(),
            fingerprint: self.fingerprint.clone(),
            runner_gate: self.runner_gate.clone(),
            error,
        })
    }
}

fn negative_cost() -> Response {
    err(
        StatusCode::UNPROCESSABLE_ENTITY,
        "cost_usd must not be negative",
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResultReq {
    run: RunIn,
    /// The committee's final TradeIdea v0.1, if it produced one.
    idea: Option<serde_json::Value>,
    /// Why there is no idea (e.g. the risk manager declined).
    rejection_reason: Option<String>,
}

async fn result(
    State(st): State<IdeasState>,
    Path(id): Path<String>,
    Json(req): Json<ResultReq>,
) -> Response {
    if !db::is_idea_id(&id) {
        return err(StatusCode::NOT_FOUND, "idea not found");
    }
    let row = match db::get(&st.pool, &id).await {
        Ok(Some(r)) => r,
        Ok(None) => return err(StatusCode::NOT_FOUND, "idea not found"),
        Err(e) => return internal(e, "get idea"),
    };
    let context = match db::run_context(&st.pool, &id, req.run.run_id).await {
        Ok(c) => c,
        Err(e) => return db_err(e, "run_context"),
    };

    // Judge before recording, so the run row carries the outcome; but record
    // the run's cost whatever happens next, including a 409.
    let hint = row
        .direction_hint
        .as_deref()
        .and_then(gate::parse_direction);
    let judged = req
        .idea
        .as_ref()
        .map(|v| gate::judge(v, &row.symbol, hint, &context.facts(), &st.cfg.gate));
    let outcome = match &judged {
        Some(GateOutcome::Judged(_, r)) if r.verdict == trade_idea::Verdict::Pass => "analyzed",
        _ => "rejected",
    };
    let Some(report) = req.run.report(None) else {
        return negative_cost();
    };
    if let Err(e) = db::finish_run(&st.pool, &id, req.run.run_id, outcome, &report).await {
        return db_err(e, "finish_run");
    }

    let rejection = req
        .rejection_reason
        .as_deref()
        .map(|r| r.chars().take(500).collect::<String>());
    let saved = match judged {
        None => {
            db::mark_rejected(
                &st.pool,
                &id,
                rejection.as_deref().unwrap_or("no_idea"),
                None,
                None,
                st.cfg.max_attempts,
            )
            .await
        }
        Some(GateOutcome::Malformed(errors)) => {
            let g = json!({ "malformed": errors });
            db::mark_rejected(
                &st.pool,
                &id,
                "malformed",
                req.idea.as_ref(),
                Some(&g),
                st.cfg.max_attempts,
            )
            .await
        }
        Some(GateOutcome::Judged(idea, report)) => {
            let ours = serde_json::to_value(&report).unwrap_or(serde_json::Value::Null);
            note_disagreement(&id, &req.run.runner_gate, &report);
            if report.verdict == trade_idea::Verdict::Pass {
                let direction = gate::direction_str(idea.direction);
                let rating = serde_json::to_value(idea.rating)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or_default();
                let f = db::AnalyzedFields {
                    direction,
                    rating: &rating,
                    entry_px: idea.entry,
                    stop_px: idea.stop,
                    target_px: idea.target,
                    idea: req.idea.as_ref().expect("judged implies an idea"),
                    gate: &ours,
                    // Good for one session, like the legacy DAY brackets.
                    expires_at: state::session_close_after(Utc::now()),
                };
                db::mark_analyzed(&st.pool, &id, &f, st.cfg.max_attempts).await
            } else {
                let reason = if report.violations.contains(&trade_idea::Violation::Hold) {
                    "hold"
                } else {
                    "gate"
                };
                db::mark_rejected(
                    &st.pool,
                    &id,
                    reason,
                    req.idea.as_ref(),
                    Some(&ours),
                    st.cfg.max_attempts,
                )
                .await
            }
        }
    };
    match saved {
        Ok(row) => Json(json!({ "idea": view(&row) })).into_response(),
        Err(e) => db_err(e, "save result"),
    }
}

/// The runner's gate and ours disagreeing means the two builds differ or
/// the runner judged against different facts. Loud, never decisive.
fn note_disagreement(
    id: &str,
    runner: &Option<serde_json::Value>,
    ours: &trade_idea::IdeaGateReport,
) {
    let theirs = runner
        .as_ref()
        .and_then(|g| g.get("verdict"))
        .and_then(|v| v.as_str());
    let ours_str = match ours.verdict {
        trade_idea::Verdict::Pass => "Pass",
        trade_idea::Verdict::Fail => "Fail",
    };
    if let Some(theirs) = theirs {
        if theirs != ours_str {
            tracing::warn!(
                idea_id = id,
                runner = theirs,
                core_api = ours_str,
                "idea gate verdicts disagree"
            );
            metrics::counter!("ideas_gate_disagreement_total").increment(1);
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FailReq {
    /// Present when an analysis run was open (agent-runner); absent for the
    /// scout, which has no run.
    #[serde(default)]
    run: Option<RunIn>,
    reason: String,
    retryable: bool,
    /// The run was refused by its spend cap.
    #[serde(default)]
    budget: bool,
}

async fn fail(
    State(st): State<IdeasState>,
    Path(id): Path<String>,
    Json(req): Json<FailReq>,
) -> Response {
    if !db::is_idea_id(&id) {
        return err(StatusCode::NOT_FOUND, "idea not found");
    }
    let reason: String = req.reason.chars().take(500).collect();
    if let Some(run) = &req.run {
        let Some(report) = run.report(Some(reason.clone())) else {
            return negative_cost();
        };
        let outcome = if req.budget { "budget" } else { "failed" };
        if let Err(e) = db::finish_run(&st.pool, &id, run.run_id, outcome, &report).await {
            return db_err(e, "finish_run");
        }
    }
    match db::mark_failed_attempt(&st.pool, &id, &reason, req.retryable, st.cfg.max_attempts).await
    {
        Ok(row) => Json(json!({ "idea": view(&row) })).into_response(),
        Err(e) => db_err(e, "mark_failed_attempt"),
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn the_market_view_carries_what_the_screen_shows_and_nothing_else() {
        let payload = json!({
            "symbol": "NVDA",
            "signals": {"rsi_14": "61.20", "sma_cross": 1, "volume_breakout": false},
            "snapshot": {"last_trade": {"price": "181.20"}},
            "daily_bars": [{"session": "2026-10-21", "close": "180.00"}],
            "news_untrusted": [{"headline": "h", "url": "https://example.com/a"}],
            "profile": {"name": "NVIDIA"},
            "asset": {"shortable": true},
        });
        let v = market_view(&payload);
        assert_eq!(v["signals"]["rsi_14"], "61.20");
        assert_eq!(v["snapshot"]["last_trade"]["price"], "181.20");
        assert_eq!(v["daily_bars"][0]["close"], "180.00");
        assert_eq!(v["news"][0]["headline"], "h");
        let keys: Vec<&String> = v.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["daily_bars", "news", "signals", "snapshot"]);
        // A payload without a part says so with a null, never an error.
        assert!(market_view(&json!({}))["news"].is_null());
    }

    #[test]
    fn a_run_log_window_defaults_to_new_york_days_and_is_clamped() {
        // 2026-10-09 13:00Z is 09:00 EDT; the ET day starts at 04:00Z.
        let now: DateTime<Utc> = "2026-10-09T13:00:00Z".parse().unwrap();
        let day = |s: &str| Ok(s.parse::<DateTime<Utc>>().unwrap());
        assert_eq!(
            runs_since(now, None, None, 7, 90),
            day("2026-10-03T04:00:00Z")
        );
        assert_eq!(
            runs_since(now, Some(""), None, 1, 90),
            day("2026-10-09T04:00:00Z")
        );
        assert_eq!(
            runs_since(now, None, Some(30), 7, 90),
            day("2026-09-10T04:00:00Z")
        );
        let since = Some("2026-10-08T00:00:00Z");
        assert_eq!(
            runs_since(now, since, Some(1), 7, 90),
            day("2026-10-08T00:00:00Z")
        );
        // Far in the past: clamped to the oldest allowed New York day.
        let far = Some("2020-01-01T00:00:00Z");
        assert_eq!(
            runs_since(now, far, None, 7, 2),
            day("2026-10-08T04:00:00Z")
        );
        assert_eq!(
            runs_since(now, None, Some(400), 7, 90),
            runs_since(now, None, Some(90), 7, 90)
        );
        assert_eq!(runs_since(now, Some("yesterday"), None, 7, 90), Err(()));
        // A zero or negative day count still means "today".
        assert_eq!(
            runs_since(now, None, Some(-3), 0, 0),
            day("2026-10-09T04:00:00Z")
        );
        // Across a clock change the window still starts at a New York midnight.
        let fall: DateTime<Utc> = "2026-11-05T15:00:00Z".parse().unwrap();
        assert_eq!(
            runs_since(fall, None, Some(7), 7, 90),
            day("2026-10-30T04:00:00Z")
        );
        let spring: DateTime<Utc> = "2026-03-10T15:00:00Z".parse().unwrap();
        assert_eq!(
            runs_since(spring, None, Some(7), 7, 90),
            day("2026-03-04T05:00:00Z")
        );
    }

    #[test]
    fn run_models_reads_only_strings() {
        assert_eq!(
            run_models(Some(&json!(["claude-opus-5-5", 3, "claude-haiku-5-5"]))),
            vec![
                "claude-opus-5-5".to_string(),
                "claude-haiku-5-5".to_string()
            ]
        );
        assert!(run_models(Some(&json!({"a": 1}))).is_empty());
        assert!(run_models(None).is_empty());
    }

    use super::*;

    #[test]
    fn symbols_are_normalized_or_refused() {
        assert_eq!(normalize_symbol(" nvda ").as_deref(), Some("NVDA"));
        assert_eq!(normalize_symbol("brk.b").as_deref(), Some("BRK.B"));
        assert_eq!(normalize_symbol("BTC/USD"), None);
        assert_eq!(normalize_symbol(""), None);
        assert_eq!(normalize_symbol("nvda.us").as_deref(), Some("NVDA"));
        assert_eq!(normalize_symbol("BRK.B.US").as_deref(), Some("BRK.B"));
    }

    #[test]
    fn fail_body_without_a_run_parses() {
        let r: FailReq =
            serde_json::from_str(r#"{"reason":"not_tradable","retryable":false}"#).unwrap();
        assert!(r.run.is_none());
        let r: FailReq = serde_json::from_str(
            r#"{"reason":"timeout","retryable":true,"run":{"run_id":7,"cost_usd":"0.42"}}"#,
        )
        .unwrap();
        assert_eq!(r.run.unwrap().run_id, 7);
    }
}
