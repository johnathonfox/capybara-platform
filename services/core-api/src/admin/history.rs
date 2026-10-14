//! `GET /admin/actions` (gap #82): the emergency sweeps recorded on this
//! account, newest first, from any browser, device or the MCP tools.
//!
//! Read-only and pool-only: the handler holds a `PgPool` and nothing else,
//! so it cannot reach the broker by construction. Mounted beside the other
//! pool-only reads rather than inside `admin::router`, which exists only
//! with the submission arm: the record of what a sweep did is most needed on
//! a host that has just been disarmed. Admin only, like the sweeps.

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::get,
    Json, Router,
};
use serde::Deserialize;
use sqlx::PgPool;

#[derive(Debug, Deserialize)]
pub struct ActionsQuery {
    pub limit: Option<i64>,
}

/// 50 by default, clamped to 1..=200.
pub fn history_limit(raw: Option<i64>) -> i64 {
    raw.unwrap_or(50).clamp(1, 200)
}

pub fn router(pool: PgPool) -> Router {
    Router::new()
        .route("/admin/actions", get(list_actions))
        .layer(axum::middleware::from_fn(
            crate::admin::guard::require_admin,
        ))
        .with_state(pool)
}

async fn list_actions(
    State(pool): State<PgPool>,
    Query(q): Query<ActionsQuery>,
) -> axum::response::Response {
    match crate::admin::db::list_admin_actions(&pool, history_limit(q.limit)).await {
        Ok((actions, total)) => {
            Json(serde_json::json!({ "total": total, "actions": actions })).into_response()
        }
        Err(e) => {
            // Never the result bodies: they name positions.
            tracing::error!(error = %e, "list admin actions failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "internal" })),
            )
                .into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limit_defaults_and_clamps() {
        assert_eq!(history_limit(None), 50);
        assert_eq!(history_limit(Some(0)), 1);
        assert_eq!(history_limit(Some(-5)), 1);
        assert_eq!(history_limit(Some(10_000)), 200);
        assert_eq!(history_limit(Some(20)), 20);
    }
}
