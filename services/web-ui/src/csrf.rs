//! Page-state access to the session's CSRF token.
//!
//! Fetched once per page via SSR and passed *into* mutating server functions
//! as an argument. A mutating server function must never call
//! `api::csrf_token` itself — see that function's doc and spec finding C1.

use dioxus::prelude::*;

use crate::api::csrf_token;

/// The session's CSRF token, or `None` while it is loading, if it could not
/// be fetched, *or* if no token is available in this deployment configuration
/// (see below).
///
/// **Settled decision 5 (do not "fix" this back): a consumer must NOT
/// hard-disable submission on `None`.** An earlier draft of this doc said the
/// opposite — that a screen with `None` "must disable its mutating controls
/// rather than submit without a token" — before the behavior below was
/// settled; that guidance is superseded.
///
/// With `AUTH_ENABLED=false`, `None` is not transient: `/auth/csrf` is not
/// mounted at all in that configuration (it lives inside `build_router`,
/// which core-api only calls when auth is enabled AND a pool exists), and
/// core-api enforces no CSRF check in that mode either. So this function
/// returns `None` forever when auth is disabled. Gating submission on
/// `token.is_some()` would leave mutating controls permanently dead in every
/// such deployment (every dev and CI environment today).
///
/// The security property this token backs is enforced server-side, not by
/// this UI: [`crate::api::place_order`] maps `None` to an empty
/// `x-csrf-token` header and submits anyway
/// ([`crate::api::csrf_header_value`]). With auth enabled, an empty header
/// always fails core-api's constant-time comparison and the request comes
/// back as a 403 — surfaced to the operator as
/// [`crate::order::state::SubmitOutcome::Forbidden`] — rather than being
/// blocked client-side before it is even sent. There is no bypass: a
/// deployment that requires a token still requires one, it just says so with
/// a server response instead of a disabled button.
///
/// `place_order` is the reference consumer for how to use a `None` token
/// correctly; a future caller of `use_csrf_token` should follow its
/// `csrf_token.as_deref()` → `csrf_header_value` → submit pattern rather than
/// branching on `is_some()`.
#[allow(dead_code)] // First caller lands in SP3 Branch 3 (the order ticket).
pub fn use_csrf_token() -> Option<String> {
    let token = use_server_future(csrf_token).ok()?;
    token().and_then(|r| r.ok())
}
