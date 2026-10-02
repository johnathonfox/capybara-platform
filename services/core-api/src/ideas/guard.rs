//! Who may call which idea routes. Runs after `require_auth`.
//!
//! - **Service-only** routes write what the scout and the agent observed or
//!   produced. A human must not be able to hand-write an "analyzed" result —
//!   the same forge path `strategy_registry::guard` closes — so `admin` is
//!   deliberately NOT admitted here.
//! - **Human-only** routes are operator decisions: ask for an analysis,
//!   dismiss, load into the ticket. The service token must not be able to
//!   make them, so agent-runner can never queue its own work or mark an idea
//!   as loaded.
//!
//! Both read the `AuthedUser` extension by hand and fail closed with 403 when
//! it's missing, like `admin::guard::require_admin`.
use axum::{
    extract::Request,
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;

use crate::auth::session::{AuthedUser, ROLE_SERVICE};

fn forbidden() -> Response {
    (StatusCode::FORBIDDEN, Json(json!({ "error": "forbidden" }))).into_response()
}

pub fn is_service(role: &str) -> bool {
    role == ROLE_SERVICE
}

pub fn is_human(role: &str) -> bool {
    !role.is_empty() && role != ROLE_SERVICE
}

pub async fn require_service(req: Request, next: Next) -> Response {
    match req.extensions().get::<AuthedUser>() {
        Some(u) if is_service(&u.role) => next.run(req).await,
        _ => forbidden(),
    }
}

pub async fn require_human(req: Request, next: Next) -> Response {
    match req.extensions().get::<AuthedUser>() {
        Some(u) if is_human(&u.role) => next.run(req).await,
        _ => forbidden(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::session::ROLE_ADMIN;

    #[test]
    fn the_policy_in_words() {
        assert!(is_service(ROLE_SERVICE));
        assert!(
            !is_service(ROLE_ADMIN),
            "admin must not forge worker results"
        );
        assert!(!is_service("trader"));
        assert!(is_human(ROLE_ADMIN));
        assert!(is_human("trader"));
        assert!(
            !is_human(ROLE_SERVICE),
            "agent-runner must not queue or load ideas"
        );
        assert!(!is_human(""));
    }
}
