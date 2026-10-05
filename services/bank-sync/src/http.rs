//! The API core-api calls. Every route needs `Authorization: Bearer
//! <BANK_SYNC_TOKEN>`; the operator's own session is checked by core-api
//! before it forwards anything here.
//!
//! Vendor failures answer 502 with Plaid's error code, never a raw 500
//! (docs/legacy/LESSONS.md, "Map upstream vendor failures to 502").

use std::sync::Arc;

use axum::{
    extract::{Path, Query, Request, State},
    http::{header, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use chrono::{Duration, Utc};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_json::json;

use crate::bank::Bank;
use crate::sync::{SyncError, Syncer};

const MAX_FIELD: usize = 256;

fn err(code: StatusCode, error: &str, message: impl Into<String>) -> Response {
    (
        code,
        Json(json!({ "error": error, "message": message.into() })),
    )
        .into_response()
}

impl IntoResponse for SyncError {
    fn into_response(self) -> Response {
        match self {
            SyncError::Bank(e) => {
                // Plaid's code and message only; neither carries a credential.
                tracing::warn!(code = %e.code, message = %e.message, "Plaid refused a request");
                err(StatusCode::BAD_GATEWAY, &e.code, e.message)
            }
            SyncError::NotFound => err(StatusCode::NOT_FOUND, "not_found", "no such bank"),
            SyncError::TokenUnreadable => err(
                StatusCode::CONFLICT,
                crate::sync::TOKEN_UNREADABLE,
                self.to_string(),
            ),
            SyncError::Seal | SyncError::Db(_) => {
                tracing::error!(error = %self, "bank-sync request failed");
                err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    "internal error",
                )
            }
        }
    }
}

async fn require_token(token: Arc<SecretString>, req: Request, next: Next) -> Response {
    let presented = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    if common::ct::ct_eq(presented.as_bytes(), token.expose_secret().as_bytes()) {
        next.run(req).await
    } else {
        err(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "bearer token required",
        )
    }
}

pub fn router<B: Bank>(syncer: Syncer<B>, token: SecretString) -> Router {
    let token = Arc::new(token);
    Router::new()
        .route("/bank/link-token", post(link_token::<B>))
        .route("/bank/items", post(link::<B>))
        .route("/bank/items/{item_id}", delete(remove::<B>))
        .route("/bank/summary", get(summary::<B>))
        .route("/bank/history", get(history::<B>))
        .route("/bank/sync", post(sync_now::<B>))
        .layer(middleware::from_fn(move |req, next| {
            require_token(Arc::clone(&token), req, next)
        }))
        .with_state(syncer)
}

async fn link_token<B: Bank>(State(s): State<Syncer<B>>) -> Result<Response, SyncError> {
    Ok(Json(json!({ "link_token": s.link_token().await? })).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LinkReq {
    public_token: String,
    #[serde(default)]
    institution_id: Option<String>,
    #[serde(default)]
    institution_name: Option<String>,
}

fn too_long(s: &Option<String>) -> bool {
    s.as_ref().is_some_and(|v| v.len() > MAX_FIELD)
}

async fn link<B: Bank>(
    State(s): State<Syncer<B>>,
    Json(req): Json<LinkReq>,
) -> Result<Response, SyncError> {
    let token = req.public_token.trim();
    if token.is_empty()
        || token.len() > MAX_FIELD
        || too_long(&req.institution_id)
        || too_long(&req.institution_name)
    {
        return Ok(err(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid",
            "invalid link request",
        ));
    }
    let item_id = s
        .link(
            token,
            req.institution_id.as_deref(),
            req.institution_name.as_deref(),
        )
        .await?;
    Ok((StatusCode::CREATED, Json(json!({ "item_id": item_id }))).into_response())
}

async fn remove<B: Bank>(
    State(s): State<Syncer<B>>,
    Path(item_id): Path<String>,
) -> Result<Response, SyncError> {
    s.remove(&item_id).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn summary<B: Bank>(State(s): State<Syncer<B>>) -> Result<Response, SyncError> {
    Ok(Json(s.summary().await?).into_response())
}

#[derive(Deserialize)]
struct HistoryQ {
    #[serde(default)]
    days: Option<i64>,
}

async fn history<B: Bank>(
    State(s): State<Syncer<B>>,
    Query(q): Query<HistoryQ>,
) -> Result<Response, SyncError> {
    let days = q.days.unwrap_or(365).clamp(1, 3650);
    let since = (Utc::now() - Duration::days(days)).date_naive();
    Ok(Json(json!({ "snapshots": s.history(since).await? })).into_response())
}

async fn sync_now<B: Bank>(State(s): State<Syncer<B>>) -> Result<Response, SyncError> {
    let (items, failed) = s.sync_all().await?;
    Ok(Json(json!({ "items": items, "failed": failed })).into_response())
}
