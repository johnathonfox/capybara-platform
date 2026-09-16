//! The admin-only gate: runs after `require_auth` (which already injected
//! `AuthedUser`) and rejects anything that isn't `role == "admin"`. Defense in
//! depth — F's setup makes the first user admin, so this is satisfied in
//! practice; the check guards future non-admin roles.

use axum::{
    extract::Request,
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;

use crate::auth::session::{AuthedUser, ROLE_ADMIN, ROLE_SERVICE};

/// Uniform 403 body for both the "no `AuthedUser` extension" (fail-closed)
/// and "authenticated but not admin" cases. Never leaks internal type paths.
fn forbidden() -> Response {
    (StatusCode::FORBIDDEN, Json(json!({ "error": "forbidden" }))).into_response()
}

/// Takes the raw request instead of an `Extension<AuthedUser>` extractor on
/// purpose: if this middleware is ever layered without `require_auth` running
/// first, the extractor would make axum reject with 500 (and leak the Rust
/// type path in the default rejection body) before this function body ever
/// runs. Reading the extension by hand lets us fail closed with 403 instead.
pub async fn require_admin(req: Request, next: Next) -> Response {
    require_role(req, next, |role| role == ROLE_ADMIN).await
}

/// The gate on `/admin/orders/cancel-all` and `/admin/positions/flatten-all`
/// only: the admin, or the service principal (#98).
///
/// `mcp-server`'s `cancel_all_orders` and `flatten_all` tools call these two
/// routes with `BOT_SERVICE_TOKEN` (its design maps them one to one), and
/// `require_admin` refused that role -- so with `MCP_ACTIONS_ENABLED=true` the
/// operator's emergency tools were advertised and could only answer
/// `forbidden`.
///
/// Admitting `service` here grants no capability that principal lacks: it can
/// already `POST /positions/{id}/close` and `/positions/{id}/cancel-orders` for
/// any instrument. Both routes only reduce exposure. `/admin/panic` is not an
/// MCP tool and stays behind [`require_admin`].
pub async fn require_admin_or_service(req: Request, next: Next) -> Response {
    require_role(req, next, |role| role == ROLE_ADMIN || role == ROLE_SERVICE).await
}

async fn require_role(req: Request, next: Next, admits: impl Fn(&str) -> bool) -> Response {
    let Some(user) = req.extensions().get::<AuthedUser>() else {
        return forbidden();
    };
    if !admits(&user.role) {
        return forbidden();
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

    fn service_app() -> Router {
        Router::new()
            .route("/x", get(|| async { StatusCode::OK }))
            .layer(axum::middleware::from_fn(require_admin_or_service))
    }

    #[tokio::test]
    async fn the_service_role_is_forbidden_by_require_admin() {
        let resp = app().oneshot(req_with_role(ROLE_SERVICE)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn require_admin_or_service_admits_exactly_those_two_roles() {
        for (role, want) in [
            (ROLE_ADMIN, StatusCode::OK),
            (ROLE_SERVICE, StatusCode::OK),
            ("trader", StatusCode::FORBIDDEN),
            ("", StatusCode::FORBIDDEN),
        ] {
            let resp = service_app().oneshot(req_with_role(role)).await.unwrap();
            assert_eq!(resp.status(), want, "role {role:?}");
        }
        let bare = HttpRequest::builder()
            .uri("/x")
            .body(Body::empty())
            .unwrap();
        let resp = service_app().oneshot(bare).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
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

    /// Regression guard: if `require_admin` is ever layered without
    /// `require_auth` running first (so no `AuthedUser` extension is
    /// present), it must fail closed with 403 — not 500.
    #[tokio::test]
    async fn missing_authed_user_extension_is_forbidden() {
        let req = HttpRequest::builder()
            .uri("/x")
            .body(Body::empty())
            .unwrap();
        let resp = app().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }
}
