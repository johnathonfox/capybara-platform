//! Client-side auth guard. web-ui makes no auth decisions of its own here
//! either — `current_user` is a proxy to core-api's `GET /auth/me`; this
//! module only reacts to whether that call came back with a user, and
//! redirects to `/login` when it didn't.
//!
//! Deliberately uses `use_resource`, not `use_server_future`: every
//! `RequireAuth`-guarded route (`/`, `/dashboard`, `/trading`) stacks this
//! guard's own suspense with `NavHeader`'s and the wrapped screen's, and that
//! combination hits a Dioxus 0.7.9 fullstack hydration bug (nested
//! `#[layout(...)]`/`Outlet` routes plus multiple independently-suspending
//! `use_server_future` calls — matches upstream dioxus-lang/dioxus#2389) that
//! makes the client-side WASM throw during `hydrate_node` and leaves the page
//! permanently non-interactive. `use_resource` never suspends, so the server
//! and client both render the identical "resolving" shell on first paint and
//! hydration never has anything to diverge on; the auth check itself, and the
//! `Outlet` mount it gates, still only happen once the fetch resolves — see
//! the explicit `None` (pending) arm below. The cost is that this fetch now
//! always runs again after hydration instead of reusing the SSR-computed
//! result — an acceptable trade for a guard that sits in front of every
//! screen in an app that is entirely behind login.
use dioxus::prelude::*;

use crate::api::{current_user, UserView};
use crate::app::Route;

/// True when there is no authenticated user. Pure and unit-tested so the
/// redirect decision doesn't require a running app to verify.
pub fn redirect_if_anon(user: &Option<UserView>) -> bool {
    user.is_none()
}

/// Layout component wrapping every protected route: resolves the current
/// user via `current_user` and redirects to `/login` when absent (including
/// on a core-api error — fail closed, never render protected content on an
/// unresolved auth check). Otherwise renders the matched child route.
#[component]
pub fn RequireAuth() -> Element {
    let user_resource = use_resource(current_user);
    // The single shared `GET /capabilities` for every protected page (B5-BL3).
    // Provided here rather than per-screen because this layout wraps every
    // protected route and is NOT remounted by navigating between them, so one
    // fetch serves `NavHeader` and whichever screen is mounted instead of one
    // each. Called unconditionally, before any early return, so its hook slot
    // is stable across the loading / redirecting / authed renders below.
    let _capabilities = crate::components::capabilities::provide_capabilities();
    let navigator = use_navigator();

    // Still resolving: render a neutral shell and do nothing else yet. This
    // is the one state the server and a freshly-hydrating client can ever
    // agree on, since neither has the fetch result yet — deciding
    // authed-vs-anon here (before the fetch resolves) would treat "unknown"
    // as "anonymous" and could bounce an already-authenticated user to
    // `/login` on every load.
    // Unconditional (Minor 2, final whole-branch review): this used to sit
    // inside the `if redirect_if_anon(&user)` block below, so the hook was
    // only ever invoked while anon. No panic today — it's tail-appended, so
    // the branch never disturbed another hook's slot index — but its body
    // captured a plain `bool` computed once outside the closure, which
    // Dioxus cannot track as a dependency; an anon -> authed -> anon
    // sequence would leave the stale first-run body in place and never
    // re-fire the redirect. Reading `user_resource()` *inside* the closure
    // makes it a tracked signal read, so the effect reruns on every change
    // to the resource's resolved value, not just once at creation.
    use_effect(move || {
        let should_redirect = user_resource()
            .map(|r| redirect_if_anon(&r.unwrap_or(None)))
            .unwrap_or(false);
        if should_redirect {
            navigator.replace(Route::Login {});
        }
    });

    let Some(result) = user_resource() else {
        return rsx! {
            div { class: "flex min-h-screen items-center justify-center text-slate-500",
                "Loading…"
            }
        };
    };

    let user: Option<UserView> = result.unwrap_or(None);

    if redirect_if_anon(&user) {
        return rsx! {
            div { class: "flex min-h-screen items-center justify-center text-slate-500",
                "Redirecting to login…"
            }
        };
    }

    rsx! {
        Outlet::<Route> {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anonymous_user_is_redirected() {
        assert!(redirect_if_anon(&None));
    }

    #[test]
    fn authenticated_user_is_not_redirected() {
        let user = Some(UserView {
            username: "alice".to_string(),
            role: "admin".to_string(),
        });
        assert!(!redirect_if_anon(&user));
    }
}
