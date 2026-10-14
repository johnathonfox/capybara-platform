//! `GET /ideas/worker` and `GET /ideas/scout` (UI gaps #69, #74, #75): the
//! committee worker's (agent-runner) and the scanner's (idea-scout) own
//! status reports, passed through. core-api never reads their settings
//! (`IDEA_WORKER_ENABLED`, `IDEA_SCAN_AT_ET`, `IDEA_LLM_*` reach its env only
//! through the shared ConfigMap; F-15): it asks the services.
//!
//! The body is checked to decode as the contract type with the right `kind`,
//! then returned verbatim. Any failure is a 503 with fixed copy: "could not
//! ask" is unknown, never idle or stopped. Human only: no service needs them,
//! and every service-token holder is the same principal.

use axum::{
    extract::State,
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use contracts::idea_ops::{kind, IdeaWorkerReport, ScoutReport};

use super::guard;

/// Largest report accepted: each is well under 4 KiB.
pub const MAX_BODY: usize = 32 * 1024;

#[derive(Clone)]
pub struct IdeaStatusState {
    http: reqwest::Client,
    worker_base: String,
    scout_base: String,
}

impl IdeaStatusState {
    /// `AGENT_RUNNER_URL` (default `http://agent-runner:8080`) and
    /// `IDEA_SCOUT_URL` (default `http://idea-scout:8080`). A bad URL is not
    /// checked here: it surfaces as a 503 per request, and never stops
    /// core-api (and so the order path) from booting.
    pub fn from_env() -> anyhow::Result<Self> {
        Self::new(
            &common::config::env_or("AGENT_RUNNER_URL", "http://agent-runner:8080"),
            &common::config::env_or("IDEA_SCOUT_URL", "http://idea-scout:8080"),
        )
    }

    pub fn new(worker_base: &str, scout_base: &str) -> anyhow::Result<Self> {
        Ok(Self {
            http: crate::passthrough::bounded_client()?,
            worker_base: worker_base.trim_end_matches('/').to_string(),
            scout_base: scout_base.trim_end_matches('/').to_string(),
        })
    }
}

pub fn router(st: IdeaStatusState) -> Router {
    Router::new()
        .route("/ideas/worker", get(worker))
        .route("/ideas/scout", get(scout))
        .layer(axum::middleware::from_fn(guard::require_human))
        .with_state(st)
}

fn unavailable(error: &'static str, message: &'static str) -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({ "error": error, "message": message })),
    )
        .into_response()
}

fn verbatim(body: Vec<u8>) -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        body,
    )
        .into_response()
}

/// The worker's report bytes, when they decode as one with the right kind.
pub async fn fetch_worker(st: &IdeaStatusState) -> Option<Vec<u8>> {
    let url = format!("{}/ideas/worker", st.worker_base);
    let body = crate::passthrough::fetch_body(&st.http, &url, MAX_BODY, "idea worker").await?;
    let r: IdeaWorkerReport = serde_json::from_slice(&body).ok()?;
    (r.kind == kind::IDEA_WORKER).then_some(body)
}

/// The scout's report bytes, when they decode as one with the right kind.
pub async fn fetch_scout(st: &IdeaStatusState) -> Option<Vec<u8>> {
    let url = format!("{}/ideas/scout", st.scout_base);
    let body = crate::passthrough::fetch_body(&st.http, &url, MAX_BODY, "idea scout").await?;
    let r: ScoutReport = serde_json::from_slice(&body).ok()?;
    (r.kind == kind::IDEA_SCOUT).then_some(body)
}

async fn worker(State(st): State<IdeaStatusState>) -> Response {
    match fetch_worker(&st).await {
        Some(body) => verbatim(body),
        None => unavailable(
            "idea_worker_status_unavailable",
            "agent-runner could not be asked what the committee worker is doing; \
             this is unknown, not idle or stopped",
        ),
    }
}

async fn scout(State(st): State<IdeaStatusState>) -> Response {
    match fetch_scout(&st).await {
        Some(body) => verbatim(body),
        None => unavailable(
            "idea_scout_status_unavailable",
            "idea-scout could not be asked about its scan schedule or its last \
             attempt; this is unknown, not idle or stopped",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::session::{AuthedUser, ROLE_ADMIN, ROLE_SERVICE};
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    const WORKER: &str = r#"{"kind":"idea_worker","generated_at_ns":2,"started_at_ns":1,"enabled":true,"state":"idle","provider":"anthropic"}"#;
    const SCOUT: &str = r#"{"kind":"idea_scout","generated_at_ns":2,"started_at_ns":1,"enabled":false,"state":"disabled","flag":"IDEA_SCOUT_ENABLED"}"#;

    /// A peer serving `body` with `status` at both report paths.
    async fn peer(status: u16, body: &'static str) -> String {
        let reply = move || async move {
            (
                StatusCode::from_u16(status).unwrap(),
                [(header::CONTENT_TYPE, "application/json")],
                body,
            )
        };
        let app = Router::new()
            .route("/ideas/worker", get(reply))
            .route("/ideas/scout", get(reply));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    fn user(role: &str) -> AuthedUser {
        AuthedUser {
            username: "u".into(),
            role: role.into(),
            csrf_token: String::new(),
        }
    }

    async fn get_as(st: IdeaStatusState, path: &str, role: Option<&str>) -> (StatusCode, String) {
        let mut req = Request::get(path).body(Body::empty()).unwrap();
        if let Some(r) = role {
            req.extensions_mut().insert(user(r));
        }
        let resp = router(st).oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    #[tokio::test]
    async fn each_report_comes_back_byte_for_byte() {
        let w = peer(200, WORKER).await;
        let s = peer(200, SCOUT).await;
        let st = IdeaStatusState::new(&w, &s).unwrap();
        assert_eq!(
            get_as(st.clone(), "/ideas/worker", Some(ROLE_ADMIN)).await,
            (StatusCode::OK, WORKER.into())
        );
        assert_eq!(
            get_as(st, "/ideas/scout", Some(ROLE_ADMIN)).await,
            (StatusCode::OK, SCOUT.into())
        );
    }

    #[tokio::test]
    async fn a_report_of_the_wrong_kind_is_unknown_not_passed_on() {
        // Both URLs pointed at the scout: the worker route must refuse it.
        let s = peer(200, SCOUT).await;
        let st = IdeaStatusState::new(&s, &s).unwrap();
        let (status, body) = get_as(st, "/ideas/worker", Some(ROLE_ADMIN)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(body.contains("idea_worker_status_unavailable"), "{body}");
        assert!(
            !body.contains("IDEA_SCOUT_ENABLED"),
            "nothing of the peer leaks: {body}"
        );
    }

    #[tokio::test]
    async fn any_failure_is_a_503_never_an_empty_report() {
        let bad = [
            peer(500, WORKER).await,
            peer(200, "not json").await,
            peer(302, "").await,
            "http://127.0.0.1:9".to_string(),
        ];
        for base in bad {
            let st = IdeaStatusState::new(&base, &base).unwrap();
            for path in ["/ideas/worker", "/ideas/scout"] {
                let (status, body) = get_as(st.clone(), path, Some(ROLE_ADMIN)).await;
                assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{base}{path}");
                assert!(body.contains("not idle or stopped"), "{body}");
            }
        }
    }

    #[tokio::test]
    async fn an_oversized_report_is_refused() {
        let huge: &'static str = Box::leak(
            format!(
                r#"{{"kind":"idea_worker","generated_at_ns":2,"started_at_ns":1,"enabled":true,"state":"idle","pad":"{}"}}"#,
                "x".repeat(MAX_BODY)
            )
            .into_boxed_str(),
        );
        let w = peer(200, huge).await;
        let st = IdeaStatusState::new(&w, &w).unwrap();
        assert_eq!(
            get_as(st, "/ideas/worker", Some(ROLE_ADMIN)).await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[tokio::test]
    async fn the_service_principal_and_anonymous_callers_are_refused() {
        let w = peer(200, WORKER).await;
        let st = IdeaStatusState::new(&w, &w).unwrap();
        assert_eq!(
            get_as(st.clone(), "/ideas/worker", Some(ROLE_SERVICE))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            get_as(st, "/ideas/worker", None).await.0,
            StatusCode::FORBIDDEN
        );
    }
}
