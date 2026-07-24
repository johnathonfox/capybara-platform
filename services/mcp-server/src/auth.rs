//! Bearer gate for the MCP endpoint. Fail closed. Never logs the token.

use axum::{
    body::Body,
    extract::State,
    http::{header, Request, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::sync::Arc;

#[derive(Clone)]
pub struct McpAuth {
    pub token: Arc<String>,
}

fn bearer(req: &Request<Body>) -> Option<String> {
    let raw = req.headers().get(header::AUTHORIZATION)?.to_str().ok()?;
    raw.strip_prefix("Bearer ").map(str::to_string)
}

pub async fn require_mcp_token(
    State(auth): State<McpAuth>,
    req: Request<Body>,
    next: Next,
) -> Response {
    match bearer(&req) {
        Some(t) if common::ct::ct_eq(t.as_bytes(), auth.token.as_bytes()) => next.run(req).await,
        _ => (StatusCode::UNAUTHORIZED, "unauthorized").into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{header, Request, StatusCode};
    use axum::routing::get;
    use axum::Router;
    use std::sync::Arc;
    use tower::ServiceExt;

    fn app() -> Router {
        Router::new()
            .route("/mcp", get(|| async { StatusCode::OK }))
            .layer(axum::middleware::from_fn_with_state(
                McpAuth {
                    token: Arc::new("secret".into()),
                },
                require_mcp_token,
            ))
    }

    #[tokio::test]
    async fn rejects_without_bearer() {
        let resp = app()
            .oneshot(Request::builder().uri("/mcp").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn accepts_matching_bearer() {
        let resp = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn rejects_wrong_bearer() {
        let resp = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .header(header::AUTHORIZATION, "Bearer nope")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    // main.rs wires the gate with `.nest_service("/mcp", mcp_service).layer(..)`,
    // not `.route("/mcp", ...)` — nesting means every sub-path under `/mcp`
    // (e.g. `/mcp/`, `/mcp/some/sub/path`) is routed to the inner service, so
    // the gate must apply uniformly across the whole subtree. The tests above
    // only exercise the exact `/mcp` route and would stay green even if a
    // future refactor (route_layer instead of layer, or a layer-ordering
    // change) let a sub-path slip past the gate. This test builds the router
    // the same way main.rs does to close that gap.
    fn nested_app() -> Router {
        let inner = tower::service_fn(|_req: Request<Body>| async move {
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(StatusCode::OK)
                    .body(Body::empty())
                    .unwrap(),
            )
        });
        Router::new()
            .nest_service("/mcp", inner)
            .layer(axum::middleware::from_fn_with_state(
                McpAuth {
                    token: Arc::new("secret".into()),
                },
                require_mcp_token,
            ))
    }

    const NESTED_PATHS: [&str; 3] = ["/mcp", "/mcp/", "/mcp/some/sub/path"];

    #[tokio::test]
    async fn nest_service_rejects_every_sub_path_without_bearer() {
        for path in NESTED_PATHS {
            let resp = nested_app()
                .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::UNAUTHORIZED,
                "path {path} should be gated"
            );
        }
    }

    #[tokio::test]
    async fn nest_service_accepts_every_sub_path_with_correct_bearer() {
        for path in NESTED_PATHS {
            let resp = nested_app()
                .oneshot(
                    Request::builder()
                        .uri(path)
                        .header(header::AUTHORIZATION, "Bearer secret")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::OK,
                "path {path} should reach the inner service"
            );
        }
    }
}
