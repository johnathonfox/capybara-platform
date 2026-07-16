//! The `/admin/*` HTTP surface: emergency cancel-all / flatten-all / panic.
//! Mounted behind `require_auth` (session + CSRF) PLUS `require_admin` (role
//! check) — see `guard.rs`. Every call writes a best-effort audit row; a write
//! failure is logged, never fails the response (mirrors D's rejection audit).

use axum::{
    extract::{Extension, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use serde::Serialize;

use crate::auth::session::AuthedUser;
use crate::submit::SubmitState;

use super::{cancel, db, flatten, guard};

/// Shared state: the same `SubmitState` (pool + paced `Arc<TradingClient>` +
/// producer + registry + limits) the D submit routes use, so emergency closes
/// and cancels share the one broker client / RateGate.
#[derive(Clone)]
pub struct AdminState {
    pub submit: SubmitState,
}

/// The response envelope every `/admin/*` endpoint returns — `200` even on
/// partial failure, since in a panic the operator must see exactly what
/// happened rather than an opaque 500.
#[derive(Debug, Default, Serialize)]
pub struct Summary {
    pub canceled: Vec<cancel::CanceledItem>,
    pub flattened: Vec<flatten::FlattenedItem>,
    pub errors: Vec<flatten::ErrorItem>,
}

pub fn router(state: AdminState) -> Router {
    Router::new()
        .route("/admin/orders/cancel-all", post(cancel::handler))
        .route("/admin/positions/flatten-all", post(flatten::handler))
        .route("/admin/panic", post(panic_handler))
        .layer(axum::middleware::from_fn(guard::require_admin))
        .with_state(state)
}

/// Cancel-all then flatten-all, in that order, merging both summaries.
async fn panic_handler(
    State(st): State<AdminState>,
    Extension(user): Extension<AuthedUser>,
) -> Response {
    let (canceled, mut errors) = cancel::cancel_all(&st.submit.client).await;
    let (flattened, flatten_errors) = flatten::flatten_all(&st.submit).await;
    errors.extend(flatten_errors);
    let summary = Summary {
        canceled,
        flattened,
        errors,
    };
    write_audit(&st, "panic", &user.username, &summary).await;
    (StatusCode::OK, Json(summary)).into_response()
}

/// Best-effort audit write: log-and-continue on failure, mirroring D's
/// rejection-audit handling (`submit::db::record_rejection`'s call sites).
pub(crate) async fn write_audit(st: &AdminState, action: &str, username: &str, summary: &Summary) {
    let result = serde_json::to_value(summary).unwrap_or(serde_json::Value::Null);
    let ts_ns = common::time::now_unix_ns();
    if let Err(e) = db::record_admin_action(&st.submit.pool, action, username, &result, ts_ns).await
    {
        tracing::error!(error = %e, action, username, "failed to persist admin_actions audit row");
    }
}
