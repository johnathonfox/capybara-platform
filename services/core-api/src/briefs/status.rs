//! `GET /briefs/worker`: agent-runner's brief worker reports itself
//! (`contracts::brief_ops::BriefWorkerReport`), passed through like
//! `ideas::status`. Any failure is a 503: unknown, never idle or stopped.

use axum::{
    extract::State,
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use contracts::brief_ops::{kind, BriefWorkerReport};

use crate::ideas::guard;

pub const MAX_BODY: usize = 32 * 1024;

#[derive(Clone)]
pub struct BriefStatusState {
    http: reqwest::Client,
    base: String,
}

impl BriefStatusState {
    /// `AGENT_RUNNER_URL` (default `http://agent-runner:8080`).
    pub fn from_env() -> anyhow::Result<Self> {
        Self::new(&common::config::env_or(
            "AGENT_RUNNER_URL",
            "http://agent-runner:8080",
        ))
    }

    pub fn new(base: &str) -> anyhow::Result<Self> {
        Ok(Self {
            http: crate::passthrough::bounded_client()?,
            base: base.trim_end_matches('/').to_string(),
        })
    }
}

pub fn router(st: BriefStatusState) -> Router {
    Router::new()
        .route("/briefs/worker", get(worker))
        .layer(axum::middleware::from_fn(guard::require_human))
        .with_state(st)
}

/// The report's bytes, when they decode with the right kind.
pub async fn fetch(st: &BriefStatusState) -> Option<Vec<u8>> {
    let url = format!("{}/briefs/worker", st.base);
    let body = crate::passthrough::fetch_body(&st.http, &url, MAX_BODY, "brief worker").await?;
    let r: BriefWorkerReport = serde_json::from_slice(&body).ok()?;
    (r.kind == kind::BRIEF_WORKER).then_some(body)
}

async fn worker(State(st): State<BriefStatusState>) -> Response {
    match fetch(&st).await {
        Some(body) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            body,
        )
            .into_response(),
        None => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "error": "brief_worker_status_unavailable",
                "message": "agent-runner could not be asked what the brief worker is doing; this is unknown, not idle or stopped",
            })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::session::{AuthedUser, ROLE_ADMIN, ROLE_SERVICE};
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    const WORKER: &str = r#"{"kind":"brief_worker","generated_at_ns":2,"started_at_ns":1,"enabled":true,"state":"idle","provider":"anthropic","run_cap_usd":"2"}"#;
    const IDEA_WORKER: &str = r#"{"kind":"idea_worker","generated_at_ns":2,"started_at_ns":1,"enabled":true,"state":"idle"}"#;

    async fn peer(status: u16, body: &'static str) -> String {
        let reply = move || async move {
            (
                StatusCode::from_u16(status).unwrap(),
                [(header::CONTENT_TYPE, "application/json")],
                body,
            )
        };
        let app = Router::new().route("/briefs/worker", get(reply));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    async fn get_as(st: BriefStatusState, role: Option<&str>) -> (StatusCode, String) {
        let mut req = Request::get("/briefs/worker").body(Body::empty()).unwrap();
        if let Some(r) = role {
            req.extensions_mut().insert(AuthedUser {
                username: "u".into(),
                role: r.into(),
                csrf_token: String::new(),
            });
        }
        let resp = router(st).oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    #[tokio::test]
    async fn the_report_comes_back_byte_for_byte() {
        let st = BriefStatusState::new(&peer(200, WORKER).await).unwrap();
        assert_eq!(
            get_as(st, Some(ROLE_ADMIN)).await,
            (StatusCode::OK, WORKER.into())
        );
    }

    #[tokio::test]
    async fn any_failure_or_the_wrong_kind_is_a_503() {
        let bad = [
            peer(200, IDEA_WORKER).await,
            peer(500, WORKER).await,
            peer(200, "not json").await,
            "http://127.0.0.1:9".to_string(),
        ];
        for base in bad {
            let (status, body) =
                get_as(BriefStatusState::new(&base).unwrap(), Some(ROLE_ADMIN)).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{base}");
            assert!(body.contains("brief_worker_status_unavailable"), "{body}");
        }
    }

    #[tokio::test]
    async fn the_service_principal_and_anonymous_callers_are_refused() {
        let st = BriefStatusState::new(&peer(200, WORKER).await).unwrap();
        assert_eq!(
            get_as(st.clone(), Some(ROLE_SERVICE)).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(get_as(st, None).await.0, StatusCode::FORBIDDEN);
    }
}
