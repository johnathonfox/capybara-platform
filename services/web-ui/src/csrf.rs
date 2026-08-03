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
///
/// Implemented with `use_resource`, not `use_server_future` (Minor 3, final
/// whole-branch review on the branch that added the first caller): every
/// `RequireAuth`-guarded screen already stacks multiple `use_resource`-based
/// fetches to avoid a Dioxus 0.7.9 fullstack hydration bug — see
/// `crate::auth::RequireAuth`'s doc comment. `use_server_future` suspends, so
/// wiring it into a guarded screen would re-add exactly the blocking
/// hydration bug that fix removed.
pub fn use_csrf_token() -> Option<String> {
    collapse(use_csrf_resource()())
}

/// The one `GET /auth/csrf` a protected page makes, shared by every consumer
/// (P-BL3).
///
/// Before this, each of [`use_csrf_token`] and [`use_csrf_state`] was its own
/// `use_resource`, and Dioxus resources are per-component-instance — so
/// `NavHeader` (Sign out) plus whichever screen was mounted (`trading` for
/// place/close/cancel, `admin_panic` for the sweep) fired **two** identical
/// authenticated GETs on every load.
///
/// Harmless as a pair of cheap reads, and fixed for the reason B5-BL3 was: it
/// is the shape that becomes a request storm the moment either copy gains a
/// restart trigger, and two independent resources can disagree transiently —
/// one control disabled on a token the other already has.
pub type CsrfResource = Resource<Result<String, ServerFnError>>;

/// Create the shared resource and publish it. Called **once**, by
/// `crate::auth::RequireAuth`, which wraps every protected route and is not
/// remounted by navigating between them.
pub fn provide_csrf() -> CsrfResource {
    let resource = use_resource(csrf_token);
    use_context_provider(|| resource)
}

/// Read the shared resource.
///
/// **Only valid under `RequireAuth`.** `use_context` panics when nothing has
/// provided the value, which is deliberate for the same reason
/// `components::capabilities::use_capabilities` gives: a component wanting a
/// CSRF token outside the auth guard would be making an authenticated request
/// from an unauthenticated page, and failing loudly in development beats
/// silently firing a second fetch. Every consumer today (`NavHeader`,
/// `screens::trading`, `screens::admin_panic`) sits inside the guard;
/// `/login`, the only route outside it, needs no token — core-api's login
/// handler is CSRF-exempt because there is no session to protect yet.
fn use_csrf_resource() -> CsrfResource {
    use_context()
}

/// The collapse itself, lifted out of the hook so **settled decision 5 is
/// pinned by tests rather than by prose** (T-BL7).
///
/// `use_csrf_token` is a Dioxus hook and nothing in this repository renders an
/// rsx tree in a test (T-BL1), so as written the one line that turns a fetch
/// `Err` into the same `None` as "still loading" had nothing asserting it. That
/// is the line an entirely reasonable-looking future edit would "improve" by
/// distinguishing the error case — and the first symptom would be a dev or CI
/// deployment where nobody can submit anything, because `AUTH_ENABLED=false`
/// makes `None` permanent rather than transient.
///
/// Generic over the error so the tests below can construct every state without
/// a `ServerFnError`, and — more to the point — so that **the return type
/// cannot carry the distinction**. Three inputs, one output type, no way for a
/// caller to tell them apart. That is the decision, expressed in the signature
/// instead of only in a doc comment.
pub(crate) fn collapse<E>(state: Option<Result<String, E>>) -> Option<String> {
    state.and_then(|r| r.ok())
}

/// The three states [`use_csrf_token`] deliberately collapses, kept apart for
/// the one consumer that genuinely needs them (W-BL4).
///
/// **This exists beside `use_csrf_token`, not instead of it.** The collapsing
/// accessor stays the default precisely so that no consumer distinguishes
/// these by accident — `csrf::collapse`'s tests exist to stop that. A caller
/// reaches for this one only when it has a reason to treat *still loading*
/// differently, and the only such reason so far is a control whose failure
/// message is alarming rather than merely wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CsrfState {
    /// `GET /auth/csrf` has not answered yet. Transient, and the ONLY state a
    /// consumer may disable a control on.
    Loading,
    /// A token is in hand.
    Ready(String),
    /// The fetch answered but produced no usable token — it failed, or
    /// `/auth/csrf` is not mounted at all because `AUTH_ENABLED=false`.
    ///
    /// **Not distinguishable further, on purpose.** In the auth-disabled case
    /// this is permanent, and core-api enforces no CSRF check in that mode
    /// either, so a consumer that disabled on it would leave mutating controls
    /// dead for the lifetime of every dev and CI deployment. Treat this as
    /// "submit anyway and let the server answer" — the same posture
    /// [`crate::api::csrf_header_value`] takes.
    Absent,
}

impl CsrfState {
    /// The token to send, collapsing back to [`use_csrf_token`]'s shape. Both
    /// non-`Ready` states send nothing, which is what keeps the server the
    /// authority.
    pub fn token(&self) -> Option<&str> {
        match self {
            CsrfState::Ready(t) => Some(t),
            CsrfState::Loading | CsrfState::Absent => None,
        }
    }

    /// Whether a control should be disabled *waiting for this*.
    ///
    /// True only for [`CsrfState::Loading`]. This is the whole of W-BL4's fix
    /// and the whole of what settled decision 5 permits: a transient wait may
    /// disable a control; a missing token may not.
    pub fn is_pending(&self) -> bool {
        matches!(self, CsrfState::Loading)
    }
}

/// The three-state view of the same fetch. See [`CsrfState`].
pub fn use_csrf_state() -> CsrfState {
    classify(use_csrf_resource()())
}

/// The pure half of [`use_csrf_state`], so the three-way split is tested
/// rather than asserted.
pub(crate) fn classify<E>(state: Option<Result<String, E>>) -> CsrfState {
    match state {
        None => CsrfState::Loading,
        Some(Ok(token)) => CsrfState::Ready(token),
        Some(Err(_)) => CsrfState::Absent,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::csrf_header_value;

    /// Stands in for a `ServerFnError`; `collapse` never inspects it, which is
    /// the property under test.
    #[derive(Debug)]
    struct FetchFailed;

    #[test]
    fn a_resolved_token_is_returned() {
        assert_eq!(
            collapse(Some(Ok::<_, FetchFailed>("t0k3n".to_string()))),
            Some("t0k3n".to_string())
        );
    }

    #[test]
    fn a_fetch_error_is_indistinguishable_from_still_loading() {
        // SETTLED DECISION 5, stated as an equality rather than as prose. The
        // three states this function collapses -- still loading, fetch failed,
        // and no token in this deployment -- must reach a consumer as one
        // value, so that no consumer can branch on the difference and
        // hard-disable submission. An edit that distinguishes the error case
        // fails here.
        let still_loading: Option<Result<String, FetchFailed>> = None;
        let fetch_failed: Option<Result<String, FetchFailed>> = Some(Err(FetchFailed));
        assert_eq!(collapse(still_loading), None);
        assert_eq!(collapse(fetch_failed), None);
        assert_eq!(
            collapse::<FetchFailed>(None),
            collapse(Some(Err(FetchFailed))),
            "a fetch failure must not be tellable apart from a pending fetch"
        );
    }

    #[test]
    fn the_three_state_view_keeps_loading_apart_from_absent() {
        // W-BL4. `use_csrf_token` must NOT tell these apart; `use_csrf_state`
        // must. Both live in this file so the contrast is unmissable.
        assert_eq!(classify::<FetchFailed>(None), CsrfState::Loading);
        assert_eq!(
            classify(Some(Err(FetchFailed))),
            CsrfState::Absent,
            "a failed or unmounted fetch is not a pending one"
        );
        assert_eq!(
            classify(Some(Ok::<_, FetchFailed>("t0k3n".into()))),
            CsrfState::Ready("t0k3n".into())
        );
    }

    #[test]
    fn only_loading_may_disable_a_control() {
        // Settled decision 5, stated as the rule a consumer must follow.
        // Disabling on `Absent` is what would leave every auth-disabled
        // deployment unable to submit anything.
        assert!(CsrfState::Loading.is_pending());
        assert!(!CsrfState::Absent.is_pending());
        assert!(!CsrfState::Ready("t".into()).is_pending());
    }

    #[test]
    fn both_non_ready_states_send_no_token() {
        // The two accessors must agree about what goes on the wire; only about
        // whether to WAIT do they differ.
        assert_eq!(CsrfState::Loading.token(), None);
        assert_eq!(CsrfState::Absent.token(), None);
        assert_eq!(CsrfState::Ready("t0k3n".into()).token(), Some("t0k3n"));
    }

    #[test]
    fn a_collapsed_none_still_submits_rather_than_blocking() {
        // The half of the decision that lives across the module boundary, and
        // the reason the collapse is safe: `None` becomes an empty header and
        // the request goes anyway. With auth enabled core-api answers 403 and
        // the operator is told so; with auth disabled there is no check to
        // fail. Gating on `is_some()` here would instead leave every mutating
        // control permanently dead in every auth-disabled deployment.
        let token = collapse::<FetchFailed>(Some(Err(FetchFailed)));
        assert_eq!(csrf_header_value(token.as_deref()), "");
    }
}
