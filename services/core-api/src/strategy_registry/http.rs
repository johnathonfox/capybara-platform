//! `/strategies` HTTP surface (Slice M): register a candidate spec, attach a
//! promotion report (verdict-driven status transition), list by status, get
//! by id. Auth-protected — mounted behind slice-L's `require_auth` (bearer
//! service token OR human session+CSRF), and the two **write** routes are
//! additionally gated by `guard::require_registry_writer`, which narrows them
//! to `service` and `admin`. `require_auth` alone was not sufficient: it
//! admits any human session, so a non-admin could forge a promotion verdict
//! (see `guard`'s module doc). Reads stay open to any authenticated session.

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::json;

use crate::strategy_registry::db::{self, StrategyStatus, Verdict};
use crate::strategy_registry::guard;

#[derive(Clone)]
pub struct StrategyRegistryState {
    pub pool: sqlx::PgPool,
}

/// The registry surface, split by whether a route **writes**.
///
/// The two POSTs are layered with [`guard::require_registry_writer`]; the
/// three GETs are not. They must be built as two `Router`s and merged, because
/// axum's `.layer()` applies to the routes registered before it — putting all
/// five in one `Router` and layering it would gate the reads too, and web-ui's
/// `/factory` screens read all three from a plain human session.
///
/// The gate lives **here rather than at the mount site in `main.rs`** so that
/// `router()` is gated by construction: anything that mounts this surface in
/// future inherits the guard instead of having to remember it.
///
/// Note that `POST /strategies` and `GET /strategies` share a path. Merging is
/// still correct — axum merges the two `MethodRouter`s and each method keeps
/// its own layers — but it is the kind of claim that compiles either way, so
/// `tests/strategy_registry_http_it.rs` asserts both halves against a real
/// router: the POST 403s without a writer principal, the GET does not.
pub fn router(state: StrategyRegistryState) -> Router {
    let writes = Router::new()
        .route("/strategies", post(register))
        .route(
            "/strategies/{id}/versions/{version}/promotion",
            post(promote),
        )
        .layer(axum::middleware::from_fn(guard::require_registry_writer))
        .with_state(state.clone());

    let reads = Router::new()
        .route("/strategies", get(list))
        .route("/strategies/{id}", get(get_one))
        .route("/strategies/{id}/promotions", get(list_promotions))
        .with_state(state);

    writes.merge(reads)
}

fn err(code: StatusCode, msg: String) -> axum::response::Response {
    (code, Json(json!({ "error": msg }))).into_response()
}

fn spec_id_of(spec: &contracts::spec::AnySpec) -> String {
    match spec {
        contracts::spec::AnySpec::V1(v1) => v1.id.clone(),
        contracts::spec::AnySpec::V2(v2) => v2.id.clone(),
    }
}

/// `POST /strategies` — body is an `AnySpec` JSON, validated via
/// `contracts::spec::parse_any` (reject a bad spec 422, mirroring D's
/// `submit_order` risk-rejection status code convention). The spec's own
/// `id` field names the strategy; the row's version auto-bumps.
async fn register(
    State(st): State<StrategyRegistryState>,
    Json(spec_json): Json<serde_json::Value>,
) -> axum::response::Response {
    let spec_text = spec_json.to_string();
    let any_spec = match contracts::spec::parse_any(&spec_text) {
        Ok(s) => s,
        Err(e) => {
            return err(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("invalid spec: {e}"),
            )
        }
    };
    let id = spec_id_of(&any_spec);

    match db::insert_candidate(&st.pool, &id, &spec_json).await {
        Ok(row) => (
            StatusCode::CREATED,
            Json(json!({ "id": row.id, "version": row.version, "status": row.status })),
        )
            .into_response(),
        Err(e) => {
            tracing::error!(error = %e, "insert_candidate failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into())
        }
    }
}

/// `POST /strategies/{id}/versions/{version}/promotion` — body is a
/// `PromotionReport` JSON (`tools/promote`'s `--submit` output). On this
/// POST-time path only the `verdict` string field is parsed out
/// (`db::Verdict::from_report_json`); the whole externally-supplied body is
/// stored as opaque `jsonb` rather than decoded into the producer's structs.
/// A report with no recognizable `verdict` is a 422 (malformed, not a
/// registry-level rejection). (The internal `GET /leaderboard` read path is
/// the one place core-api links `crates/promotion`, to decode the `backtest`
/// block of an already-persisted report.)
///
/// A promotion against a NONEXISTENT `(id, version)` is a clean 404, not a
/// raw 500 from `strategy_promotions`' foreign-key violation: existence is
/// checked (via `db::get_by_id`) before `record_promotion` ever runs.
async fn promote(
    State(st): State<StrategyRegistryState>,
    Path((id, version)): Path<(String, i32)>,
    Json(report): Json<serde_json::Value>,
) -> axum::response::Response {
    let Some(verdict) = Verdict::from_report_json(&report) else {
        return err(
            StatusCode::UNPROCESSABLE_ENTITY,
            "promotion report has no recognizable verdict field".into(),
        );
    };

    match db::get_by_id(&st.pool, &id).await {
        Ok(rows) => {
            if !rows.iter().any(|r| r.version == version) {
                return err(
                    StatusCode::NOT_FOUND,
                    format!("unknown strategy {id} version {version}"),
                );
            }
        }
        Err(e) => {
            tracing::error!(error = %e, id, "get_by_id failed (promotion existence check)");
            return err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into());
        }
    }

    match db::record_promotion(&st.pool, &id, version, &report, verdict).await {
        Ok(status) => (
            StatusCode::OK,
            Json(json!({ "id": id, "version": version, "status": status })),
        )
            .into_response(),
        Err(e) => {
            tracing::error!(error = %e, id, version, "record_promotion failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into())
        }
    }
}

#[derive(Deserialize)]
struct StatusQuery {
    status: Option<String>,
}

fn parse_status(raw: &str) -> Option<StrategyStatus> {
    match raw {
        "candidate" => Some(StrategyStatus::Candidate),
        "approved" => Some(StrategyStatus::Approved),
        "rejected" => Some(StrategyStatus::Rejected),
        "retired" => Some(StrategyStatus::Retired),
        _ => None,
    }
}

/// `GET /strategies?status=<s>` — list rows at that status. A missing or
/// unrecognized `status` query param is a 400 — the endpoint always filters;
/// there is no "list everything" mode in v1 (YAGNI).
async fn list(
    State(st): State<StrategyRegistryState>,
    Query(q): Query<StatusQuery>,
) -> axum::response::Response {
    let Some(status) = q.status.as_deref().and_then(parse_status) else {
        return err(
            StatusCode::BAD_REQUEST,
            "missing or unrecognized ?status= (candidate|approved|rejected|retired)".into(),
        );
    };
    match db::list_by_status(&st.pool, status).await {
        Ok(rows) => (StatusCode::OK, Json(rows)).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "list_by_status failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into())
        }
    }
}

/// `GET /strategies/{id}` — every version of `id`, newest first.
async fn get_one(
    State(st): State<StrategyRegistryState>,
    Path(id): Path<String>,
) -> axum::response::Response {
    match db::get_by_id(&st.pool, &id).await {
        Ok(rows) if rows.is_empty() => err(StatusCode::NOT_FOUND, format!("unknown strategy {id}")),
        Ok(rows) => (StatusCode::OK, Json(rows)).into_response(),
        Err(e) => {
            tracing::error!(error = %e, id, "get_by_id failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into())
        }
    }
}

/// `GET /strategies/{id}/promotions` — every promotion attempt recorded
/// against `id`, newest first. An id with zero attempts (never promoted, or
/// unknown entirely) returns `[]`, NOT 404 — a strategy legitimately has no
/// promotion history until the first promotion attempt runs, and this
/// endpoint answers "what's the history" rather than "does this id exist"
/// (existence is `GET /strategies/{id}`'s job).
async fn list_promotions(
    State(st): State<StrategyRegistryState>,
    Path(id): Path<String>,
) -> axum::response::Response {
    match db::list_promotions(&st.pool, &id).await {
        Ok(rows) => (StatusCode::OK, Json(rows)).into_response(),
        Err(e) => {
            tracing::error!(error = %e, id, "list_promotions failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_status_recognizes_every_named_status() {
        assert_eq!(parse_status("candidate"), Some(StrategyStatus::Candidate));
        assert_eq!(parse_status("approved"), Some(StrategyStatus::Approved));
        assert_eq!(parse_status("rejected"), Some(StrategyStatus::Rejected));
        assert_eq!(parse_status("retired"), Some(StrategyStatus::Retired));
        assert_eq!(parse_status("bogus"), None);
    }

    #[test]
    fn spec_id_of_reads_the_v1_example_fixtures_id() {
        let v1_json = include_str!("../../../../contracts/schemas/examples/btc-reversion-v1.json");
        let v1 = contracts::spec::parse_any(v1_json).unwrap();
        assert_eq!(spec_id_of(&v1), "btc-reversion-v1");
    }
}
