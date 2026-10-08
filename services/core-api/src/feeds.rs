//! `GET /feeds` (gap #56): feed-handlers' own report of what it armed at
//! boot, passed through. core-api cannot read feed-handlers' settings any
//! other way, and must not parse its env a second time (F-15: a label
//! nothing forces to be true).
//!
//! A bounded client (timeouts, no redirects, a 64 KiB body cap). Any failure
//! is a 503 with fixed copy, never an empty or "nothing armed" list: "could
//! not ask" is not "nothing is running". The body is checked to be a
//! `contracts::feeds::FeedsReport` and then returned verbatim.

use std::time::Duration;

use axum::{
    extract::State,
    http::{header, StatusCode},
    response::IntoResponse,
    routing::get,
    Json, Router,
};

/// Largest report accepted. A few dozen rows is a few KiB.
pub const MAX_BODY: usize = 64 * 1024;

#[derive(Clone)]
pub struct FeedsState {
    http: reqwest::Client,
    base: String,
}

impl FeedsState {
    /// `FEED_HANDLERS_URL` (default `http://feed-handlers:8080`).
    pub fn from_env() -> anyhow::Result<Self> {
        Self::new(&common::config::env_or(
            "FEED_HANDLERS_URL",
            "http://feed-handlers:8080",
        ))
    }

    pub fn new(base: &str) -> anyhow::Result<Self> {
        Ok(Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(3))
                .connect_timeout(Duration::from_secs(1))
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            base: base.trim_end_matches('/').to_string(),
        })
    }
}

pub fn router(st: FeedsState) -> Router {
    Router::new().route("/feeds", get(feeds)).with_state(st)
}

fn unavailable() -> axum::response::Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({
            "error": "feed_status_unavailable",
            "message": "feed-handlers could not be asked what it armed; this is unknown, not \"nothing armed\"",
        })),
    )
        .into_response()
}

/// The report's bytes, or `None` on any failure.
pub async fn fetch(st: &FeedsState) -> Option<Vec<u8>> {
    let resp = match st.http.get(format!("{}/feeds", st.base)).send().await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(
                kind = if e.is_timeout() { "timeout" } else { "connect" },
                "feed status read failed"
            );
            return None;
        }
    };
    if !resp.status().is_success() {
        tracing::warn!(status = resp.status().as_u16(), "feed status read refused");
        return None;
    }
    if resp.content_length().is_some_and(|n| n as usize > MAX_BODY) {
        return None;
    }
    let mut resp = resp;
    let mut body = Vec::new();
    loop {
        match resp.chunk().await {
            Ok(Some(c)) => {
                body.extend_from_slice(&c);
                if body.len() > MAX_BODY {
                    tracing::warn!("feed status body over the cap");
                    return None;
                }
            }
            Ok(None) => break,
            Err(_) => return None,
        }
    }
    serde_json::from_slice::<contracts::feeds::FeedsReport>(&body)
        .ok()
        .map(|_| body)
}

async fn feeds(State(st): State<FeedsState>) -> axum::response::Response {
    match fetch(&st).await {
        Some(body) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            body,
        )
            .into_response(),
        None => unavailable(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    const REPORT: &str = r#"{"generated_at_ns":2,"started_at_ns":1,"feeds":[{"name":"crypto_venues","kind":"crypto_quotes","armed":false,"running":false,"disarmed_reason":"flag_off","flag":"CRYPTO_VENUES","instrument_ids":[]}]}"#;

    async fn upstream(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app.into_make_service())
                .await
                .unwrap()
        });
        format!("http://{addr}/")
    }

    async fn ask(base: &str) -> (StatusCode, String) {
        let resp = router(FeedsState::new(base).unwrap())
            .oneshot(Request::get("/feeds").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    fn serving(status: StatusCode, body: &'static str) -> Router {
        Router::new().route("/feeds", get(move || async move { (status, body) }))
    }

    #[tokio::test]
    async fn a_report_passes_through_byte_identical() {
        let base = upstream(serving(StatusCode::OK, REPORT)).await;
        assert_eq!(ask(&base).await, (StatusCode::OK, REPORT.to_string()));
    }

    #[tokio::test]
    async fn every_failure_is_a_503_never_an_empty_list() {
        // Nothing listening.
        let (status, body) = ask("http://127.0.0.1:9").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            body.contains("feed_status_unavailable") && !body.contains("\"feeds\""),
            "{body}"
        );
        for app in [
            serving(StatusCode::INTERNAL_SERVER_ERROR, REPORT),
            serving(StatusCode::OK, "not json"),
            serving(StatusCode::OK, r#"{"unexpected":true}"#),
            Router::new().route(
                "/feeds",
                get(|| async { axum::response::Redirect::temporary("/elsewhere") }),
            ),
            Router::new().route("/feeds", get(|| async { "x".repeat(MAX_BODY + 1) })),
        ] {
            let base = upstream(app).await;
            assert_eq!(ask(&base).await.0, StatusCode::SERVICE_UNAVAILABLE);
        }
    }
}
