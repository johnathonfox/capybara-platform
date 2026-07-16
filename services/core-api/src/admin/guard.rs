//! The admin-only gate: runs after `require_auth` (which already injected
//! `AuthedUser`) and rejects anything that isn't `role == "admin"`. Defense in
//! depth — F's setup makes the first user admin, so this is satisfied in
//! practice; the check guards future non-admin roles.

use axum::{
    extract::{Extension, Request},
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;

use crate::auth::session::AuthedUser;

pub async fn require_admin(
    Extension(user): Extension<AuthedUser>,
    req: Request,
    next: Next,
) -> Response {
    if user.role != "admin" {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "forbidden" }))).into_response();
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request as HttpRequest, routing::get, Router};
    use tower::ServiceExt;

    fn app() -> Router {
        Router::new()
            .route("/x", get(|| async { StatusCode::OK }))
            .layer(axum::middleware::from_fn(require_admin))
    }

    fn req_with_role(role: &str) -> HttpRequest<Body> {
        let mut req = HttpRequest::builder()
            .uri("/x")
            .body(Body::empty())
            .unwrap();
        req.extensions_mut().insert(AuthedUser {
            username: "u".to_string(),
            role: role.to_string(),
            csrf_token: "t".to_string(),
        });
        req
    }

    #[tokio::test]
    async fn non_admin_role_is_forbidden() {
        let resp = app().oneshot(req_with_role("trader")).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn admin_role_passes_through() {
        let resp = app().oneshot(req_with_role("admin")).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }
}
