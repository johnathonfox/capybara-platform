//! Page-state access to the session's CSRF token.
//!
//! Fetched once per page via SSR and passed *into* mutating server functions
//! as an argument. A mutating server function must never call
//! `api::csrf_token` itself — see that function's doc and spec finding C1.

use dioxus::prelude::*;

use crate::api::csrf_token;

/// The session's CSRF token, or `None` while it is loading or if it could not
/// be fetched. A screen with `None` must disable its mutating controls rather
/// than submit without a token: core-api would reject the request anyway, and
/// a disabled control says so before the user commits to an action.
#[allow(dead_code)] // First caller lands in SP3 Branch 3 (the order ticket).
pub fn use_csrf_token() -> Option<String> {
    let token = use_server_future(csrf_token).ok()?;
    token().and_then(|r| r.ok())
}
