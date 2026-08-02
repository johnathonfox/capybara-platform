//! The strategy-registry **write** gate: runs after `require_auth` (which has
//! already injected `AuthedUser`) and admits only the principals allowed to
//! mint registry state — the `service` token that `agent-runner` and
//! `tools/promote` present, and a human `admin`. Any other authenticated
//! caller, including an ordinary `trader` session, is refused 403.
//!
//! # Why this exists
//!
//! `require_auth` admits *either* a service bearer token *or* any human
//! session + CSRF. Before this gate, both were equally sufficient for
//! `POST /strategies` and
//! `POST /strategies/{id}/versions/{version}/promotion` — so a logged-in
//! non-admin could POST a hand-written `{"verdict": "Pass"}` at a strategy
//! version and flip it to `approved`, bypassing `crates/promotion`'s geometry
//! recompute and the backtest entirely. A forged strategy is then
//! indistinguishable from a legitimately gated one, and it ranks on the
//! leaderboard, because the leaderboard's `parse_backtest` reads whatever
//! jsonb was stored.
//!
//! `admin::guard::require_admin` could not be reused: it rejects every role
//! but `admin`, which would 403 the service token that is the *legitimate*
//! writer here.
//!
//! # Why only the POSTs are layered
//!
//! The three GET routes stay readable by any authenticated session. web-ui's
//! `/factory` and `/factory/:id` screens are plain human sessions and read all
//! three; gating reads would break them for no security gain, since the
//! registry holds no secret — the defect is forged *writes*.
//!
//! # What this deliberately does not do
//!
//! `service` is one shared principal: `agent-runner` holds the same
//! `BOT_SERVICE_TOKEN` as `tools/promote`, and `promote` parses only the
//! `verdict` string out of a body it otherwise stores as opaque jsonb. So a
//! token holder can still self-assert a verdict that no gauntlet produced.
//! This gate closes the *human* forge path and nothing more — see
//! `docs/BACKLOG.md` R-BL4 for the remainder.

use axum::{
    extract::Request,
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;

use crate::auth::session::{AuthedUser, ROLE_ADMIN, ROLE_SERVICE};

/// Uniform 403 body, shared by the "no `AuthedUser` extension" (fail-closed)
/// and "authenticated but not a writer" cases. Deliberately does not name
/// which role was presented or which are accepted: a `trader` probing the
/// route learns only that it is refused.
fn forbidden() -> Response {
    (StatusCode::FORBIDDEN, Json(json!({ "error": "forbidden" }))).into_response()
}

/// Whether `role` may write to the strategy registry.
///
/// Pure and separately tested so the policy itself is pinned independently of
/// the middleware plumbing around it — this one predicate is the whole
/// security decision, and a change to it should have to break a test that
/// states the policy in words.
pub fn may_write(role: &str) -> bool {
    role == ROLE_SERVICE || role == ROLE_ADMIN
}

/// Registry-write gate. Takes the raw `Request` rather than an
/// `Extension<AuthedUser>` extractor for the same reason `require_admin`
/// does: if this middleware were ever layered without `require_auth` running
/// first, the extractor would make axum reject with 500 *before* this body
/// ran, leaking the Rust type path in the default rejection message. Reading
/// the extension by hand fails closed with 403 instead.
pub async fn require_registry_writer(req: Request, next: Next) -> Response {
    let Some(user) = req.extensions().get::<AuthedUser>().cloned() else {
        return forbidden();
    };
    if !may_write(&user.role) {
        tracing::warn!(
            username = %user.username,
            role = %user.role,
            path = %req.uri().path(),
            "strategy registry write refused: role may not write"
        );
        return forbidden();
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request as HttpRequest, routing::post, Router};
    use tower::ServiceExt;

    fn app() -> Router {
        Router::new()
            .route("/strategies", post(|| async { StatusCode::CREATED }))
            .layer(axum::middleware::from_fn(require_registry_writer))
    }

    fn req_with_role(role: &str) -> HttpRequest<Body> {
        let mut req = HttpRequest::builder()
            .uri("/strategies")
            .method("POST")
            .body(Body::empty())
            .unwrap();
        req.extensions_mut().insert(AuthedUser {
            username: "u".to_string(),
            role: role.to_string(),
            csrf_token: "t".to_string(),
        });
        req
    }

    /// The policy, stated in one place. `service` is `agent-runner` and
    /// `tools/promote`; `admin` is the operator. Everything else is refused.
    #[test]
    fn only_service_and_admin_may_write() {
        assert!(may_write("service"));
        assert!(may_write("admin"));
        assert!(!may_write("trader"));
        assert!(!may_write(""));
        assert!(
            !may_write("Service"),
            "role compare must be exact, not case-folded"
        );
        assert!(
            !may_write("service "),
            "no trimming — an exact match or nothing"
        );
    }

    /// R-BL1 itself: the finding was that an ordinary authenticated human
    /// could forge an approval. This is the test that says they cannot.
    #[tokio::test]
    async fn a_non_admin_human_session_is_refused() {
        let resp = app().oneshot(req_with_role("trader")).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    /// The legitimate writer. `require_auth` mints exactly this role for a
    /// valid `BOT_SERVICE_TOKEN`; if this ever 403s, `agent-runner` and
    /// `tools/promote --submit` both stop working.
    #[tokio::test]
    async fn the_service_token_principal_passes_through() {
        let resp = app().oneshot(req_with_role("service")).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
    }

    #[tokio::test]
    async fn an_admin_passes_through() {
        let resp = app().oneshot(req_with_role("admin")).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
    }

    /// Fail closed, and with 403 rather than a 500 that would leak the
    /// `AuthedUser` type path — mislayering must not be more permissive than
    /// correct layering, nor more informative.
    #[tokio::test]
    async fn a_missing_authed_user_extension_is_forbidden() {
        let req = HttpRequest::builder()
            .uri("/strategies")
            .method("POST")
            .body(Body::empty())
            .unwrap();
        let resp = app().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }
}
