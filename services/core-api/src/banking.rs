//! `/banking/*` — the operator's door to bank-sync (read-only net worth,
//! DECISIONS 18).
//!
//! core-api never talks to Plaid and holds no bank data: it checks that the
//! caller is a human operator, then forwards to bank-sync over
//! `BANK_SYNC_TOKEN` and hands the answer back verbatim (status and body),
//! like `scanner.rs` does with the scan.
//!
//! **Human-only, reads included.** The service token is what agent-runner
//! and idea-scout hold; bank balances and account names must never be
//! reachable with it, so no agent can pull them into a prompt.

use std::sync::Arc;
use std::time::Duration;

use axum::{
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde_json::json;

#[derive(Clone)]
pub struct BankingState {
    inner: Arc<Inner>,
}

struct Inner {
    http: reqwest::Client,
    base: String,
    /// `None` when `BANK_SYNC_TOKEN` is unset: every route answers 503.
    token: Option<String>,
}

impl BankingState {
    pub fn from_env() -> Self {
        let token = std::env::var("BANK_SYNC_TOKEN")
            .ok()
            .filter(|t| !t.trim().is_empty());
        let base = common::config::env_or("BANK_SYNC_URL", "http://bank-sync:8080")
            .trim_end_matches('/')
            .to_string();
        Self::new(base, token)
    }

    pub fn new(base: String, token: Option<String>) -> Self {
        let http = reqwest::Client::builder()
            // Linking runs Plaid's exchange plus the first sync.
            .timeout(Duration::from_secs(60))
            .build()
            .expect("reqwest client builds");
        Self {
            inner: Arc::new(Inner { http, base, token }),
        }
    }

    pub fn configured(&self) -> bool {
        self.inner.token.is_some()
    }
}

pub fn router(st: BankingState) -> Router {
    Router::new()
        .route("/banking/summary", get(summary))
        .route("/banking/history", get(history))
        .route("/banking/link-token", post(link_token))
        .route("/banking/items", post(link))
        .route("/banking/items/{item_id}/remove", post(remove))
        .route("/banking/sync", post(sync_now))
        .layer(axum::middleware::from_fn(
            crate::ideas::guard::require_human,
        ))
        .with_state(st)
}

fn unavailable(msg: &str) -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({ "error": "banking_unavailable", "message": msg })),
    )
        .into_response()
}

/// Item ids are Plaid's opaque ids; keep the path segment boring.
fn valid_item_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

async fn forward(st: &BankingState, method: Method, path: &str, body: Option<Bytes>) -> Response {
    let Some(token) = &st.inner.token else {
        return unavailable("banking is not configured on this deployment");
    };
    let url = format!("{}{}", st.inner.base, path);
    let mut req = st.inner.http.request(method, &url).bearer_auth(token);
    if let Some(b) = body {
        req = req.header("content-type", "application/json").body(b);
    }
    match req.send().await {
        Ok(resp) => {
            let status =
                StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            match resp.bytes().await {
                Ok(bytes) => (
                    status,
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    bytes,
                )
                    .into_response(),
                Err(e) => {
                    tracing::warn!(error = %e, path, "bank-sync body unreadable");
                    unavailable("bank-sync answered unreadably")
                }
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, path, "bank-sync unreachable");
            unavailable("bank-sync is unreachable")
        }
    }
}

async fn summary(State(st): State<BankingState>) -> Response {
    forward(&st, Method::GET, "/bank/summary", None).await
}

async fn history(State(st): State<BankingState>, RawQuery(q): RawQuery) -> Response {
    // Only `days`, and only digits: nothing else is forwarded.
    let days = q
        .as_deref()
        .unwrap_or("")
        .split('&')
        .find_map(|kv| kv.strip_prefix("days="))
        .filter(|d| !d.is_empty() && d.len() <= 5 && d.bytes().all(|b| b.is_ascii_digit()));
    let path = match days {
        Some(d) => format!("/bank/history?days={d}"),
        None => "/bank/history".to_string(),
    };
    forward(&st, Method::GET, &path, None).await
}

async fn link_token(State(st): State<BankingState>) -> Response {
    forward(&st, Method::POST, "/bank/link-token", None).await
}

async fn link(State(st): State<BankingState>, body: Bytes) -> Response {
    if body.len() > 4096 {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({ "error": "too_large" })),
        )
            .into_response();
    }
    forward(&st, Method::POST, "/bank/items", Some(body)).await
}

async fn remove(State(st): State<BankingState>, Path(item_id): Path<String>) -> Response {
    if !valid_item_id(&item_id) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "invalid item id" })),
        )
            .into_response();
    }
    forward(&st, Method::DELETE, &format!("/bank/items/{item_id}"), None).await
}

async fn sync_now(State(st): State<BankingState>) -> Response {
    forward(&st, Method::POST, "/bank/sync", None).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::session::{AuthedUser, ROLE_SERVICE};
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    async fn status_as(role: Option<&str>, configured: bool) -> StatusCode {
        let st = BankingState::new(
            // Nothing listens here; only reached when configured and admitted.
            "http://127.0.0.1:9".into(),
            configured.then(|| "tok".to_string()),
        );
        let mut req = Request::builder()
            .uri("/banking/summary")
            .body(Body::empty())
            .unwrap();
        if let Some(r) = role {
            req.extensions_mut().insert(AuthedUser {
                username: "u".into(),
                role: r.into(),
                csrf_token: String::new(),
            });
        }
        router(st).oneshot(req).await.unwrap().status()
    }

    #[tokio::test]
    async fn only_a_human_gets_through_and_the_service_token_never_does() {
        assert_eq!(status_as(None, true).await, StatusCode::FORBIDDEN);
        assert_eq!(
            status_as(Some(ROLE_SERVICE), true).await,
            StatusCode::FORBIDDEN
        );
        // Admitted, but no token configured / nothing listening: an honest 503.
        assert_eq!(
            status_as(Some("operator"), false).await,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            status_as(Some("operator"), true).await,
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[test]
    fn item_ids_are_plain() {
        assert!(valid_item_id("eVBnVMp7zdTJLkRNr33Rs6zr7KNJqBFL9DrE6"));
        assert!(!valid_item_id("../admin"));
        assert!(!valid_item_id(""));
        assert!(!valid_item_id("a?b=c"));
    }
}
