//! `/factory/runs`: the scheduled factory's run records
//! ([`contracts::factory_run`]). A record of what happened; nothing reads it
//! to decide anything, and it cannot register, approve or activate.

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use contracts::factory_run::{FactoryOutcome, FactoryRun, MAX_ERROR_CHARS};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::json;
use sqlx::{PgPool, Row};

use super::StrategyRegistryState;

const MAX_LIMIT: i64 = 200;

/// Why a report is not one a factory could have sent; `None` when it is fine.
fn problem(r: &FactoryRun) -> Option<&'static str> {
    if r.strategy_id.is_empty() || r.instrument_id.is_empty() {
        Some("strategy_id and instrument_id are required")
    } else if r.cost_usd < Decimal::ZERO {
        Some("cost_usd is negative")
    } else if r.finished_at_ns < r.started_at_ns {
        Some("the run finished before it started")
    } else if i32::try_from(r.calls).is_err() {
        Some("calls is out of range")
    } else if r
        .error
        .as_ref()
        .is_some_and(|e| e.chars().count() > MAX_ERROR_CHARS)
    {
        Some("error is too long")
    } else {
        None
    }
}

/// Store a run; `false` if it was already stored.
pub async fn insert(pool: &PgPool, r: &FactoryRun) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "INSERT INTO factory_runs (strategy_id, instrument_id, objective, started_at_ns, \
            finished_at_ns, outcome, version, error, cost_usd, calls, fingerprint) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) \
         ON CONFLICT (strategy_id, started_at_ns) DO NOTHING",
    )
    .bind(&r.strategy_id)
    .bind(&r.instrument_id)
    .bind(&r.objective)
    .bind(r.started_at_ns)
    .bind(r.finished_at_ns)
    .bind(r.outcome.as_str())
    .bind(r.version)
    .bind(&r.error)
    .bind(r.cost_usd)
    .bind(i32::try_from(r.calls).unwrap_or(i32::MAX))
    .bind(r.fingerprint.as_ref().map(sqlx::types::Json))
    .execute(pool)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Newest first, one lineage's or all.
pub async fn list(
    pool: &PgPool,
    strategy_id: Option<&str>,
    limit: i64,
) -> Result<Vec<FactoryRun>, sqlx::Error> {
    sqlx::query(
        "SELECT * FROM factory_runs WHERE $1::text IS NULL OR strategy_id = $1 \
         ORDER BY started_at_ns DESC, id DESC LIMIT $2",
    )
    .bind(strategy_id)
    .bind(limit.clamp(1, MAX_LIMIT))
    .fetch_all(pool)
    .await?
    .iter()
    .map(|r| {
        let outcome: String = r.try_get("outcome")?;
        let outcome: FactoryOutcome =
            serde_json::from_value(json!(outcome)).map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
        Ok(FactoryRun {
            strategy_id: r.try_get("strategy_id")?,
            instrument_id: r.try_get("instrument_id")?,
            objective: r.try_get("objective")?,
            started_at_ns: r.try_get("started_at_ns")?,
            finished_at_ns: r.try_get("finished_at_ns")?,
            outcome,
            version: r.try_get("version")?,
            error: r.try_get("error")?,
            cost_usd: r.try_get("cost_usd")?,
            calls: r.try_get::<i32, _>("calls")?.unsigned_abs(),
            fingerprint: r
                .try_get::<Option<sqlx::types::Json<_>>, _>("fingerprint")?
                .map(|j| j.0),
        })
    })
    .collect()
}

fn failed(e: sqlx::Error) -> Response {
    tracing::error!(error = %e, "factory runs");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "error": "database error" })),
    )
        .into_response()
}

/// `POST /factory/runs`: 201 when stored, 200 when it already was.
pub(super) async fn post_run(
    State(st): State<StrategyRegistryState>,
    Json(run): Json<FactoryRun>,
) -> Response {
    if let Some(why) = problem(&run) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": why })),
        )
            .into_response();
    }
    match insert(&st.pool, &run).await {
        Ok(new) => {
            let code = if new {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            (code, Json(json!({ "stored": new }))).into_response()
        }
        Err(e) => failed(e),
    }
}

#[derive(Deserialize)]
pub(super) struct ListParams {
    strategy_id: Option<String>,
    limit: Option<i64>,
}

/// `GET /factory/runs?strategy_id&limit` → `{ runs }`, newest first.
pub(super) async fn list_runs(
    State(st): State<StrategyRegistryState>,
    Query(p): Query<ListParams>,
) -> Response {
    match list(&st.pool, p.strategy_id.as_deref(), p.limit.unwrap_or(20)).await {
        Ok(runs) => Json(json!({ "runs": runs })).into_response(),
        Err(e) => failed(e),
    }
}
