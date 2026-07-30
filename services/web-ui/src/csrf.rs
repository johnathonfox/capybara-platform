//! Page-state access to the session's CSRF token.
//!
//! Fetched once per page via SSR and passed *into* mutating server functions
//! as an argument. A mutating server function must never call
//! `api::csrf_token` itself — see that function's doc and spec finding C1.

use dioxus::prelude::*;

use crate::api::csrf_token;

/// The session's CSRF token, or `None` while it is loading, if it could not
/// be fetched, or if no token is available in this deployment configuration
/// (see below). A screen with `None` must disable its mutating controls
/// rather than submit without a token — a disabled control says so before
/// the user commits to an action, rather than letting a submit round-trip
/// fail after the fact.
///
/// With `AUTH_ENABLED=false`, `None` is not transient: `/auth/csrf` is not
/// mounted at all in that configuration (it lives inside `build_router`,
/// which core-api only calls when auth is enabled AND a pool exists), and
/// core-api enforces no CSRF check in that mode either. So this function
/// returns `None` forever when auth is disabled. A consuming screen must not
/// treat "no token" as a permanent hard failure without accounting for that
/// configuration — e.g. gating solely on `token.is_some()` would leave
/// mutating controls disabled for the lifetime of an `AUTH_ENABLED=false`
/// deployment.
// First caller lands in SP3 Branch 3 (the order ticket), wiring this into
// `/trading` — the most suspense-loaded route. `use_resource`, not
// `use_server_future` (Minor 3, final whole-branch review): every
// `RequireAuth`-guarded screen already stacks multiple `use_resource`-based
// fetches to avoid a Dioxus 0.7.9 fullstack hydration bug — see
// `crate::auth::RequireAuth`'s doc comment. `use_server_future` suspends, so
// wiring it into a guarded screen would re-add exactly the blocking hydration
// bug this branch fixed; converting ahead of that caller removes the footgun
// instead of leaving a comment for the next implementer to trip over.
#[allow(dead_code)]
pub fn use_csrf_token() -> Option<String> {
    let token = use_resource(csrf_token);
    token().and_then(|r| r.ok())
}
