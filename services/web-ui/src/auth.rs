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

/// What `GET /auth/me` has told us so far. The outer `Option` is "has the
/// fetch resolved"; the inner one is "did it name a user" — see
/// [`should_redirect`], where keeping the two apart is the whole point.
pub type AuthState = Option<Result<Option<UserView>, ServerFnError>>;

/// True when there is no authenticated user. Pure and unit-tested so the
/// redirect decision doesn't require a running app to verify.
pub fn redirect_if_anon(user: &Option<UserView>) -> bool {
    user.is_none()
}

/// Whether the guard should bounce to `/login`, given the resource's current
/// state. **The outer `Option` is the whole point** (T-BL5).
///
/// `None` means `GET /auth/me` has not answered yet, and it must NOT redirect:
/// treating "unknown" as "anonymous" would bounce an already-authenticated
/// operator to `/login` on every single load, and it is also the one state the
/// server and a freshly-hydrating client can agree on.
///
/// An `Err` **does** redirect — fail closed. A guard that cannot establish a
/// session must never render protected content, and unlike the pending case
/// this is a real answer about our ability to ask.
///
/// Extracted from the `use_effect` so it can be tested at all. The half this
/// does not capture is the *reactivity*: that the effect is unconditional and
/// reads the resource inside its closure. See the comment at the call site —
/// that half is still uncovered, and it is the half a refactor breaks.
pub fn should_redirect(resource: AuthState) -> bool {
    match resource {
        None => false,
        Some(result) => redirect_if_anon(&result.unwrap_or(None)),
    }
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
    // each.
    let _capabilities = crate::components::capabilities::provide_capabilities();
    // Gap #46: the shared platform-health read (nav dot + `/system`).
    let _system_health = crate::components::system_health::provide_system_health();
    // ...and the single shared `GET /auth/csrf` (P-BL3), for the same reason
    // and with the same lifetime. Both are called unconditionally, before any
    // early return, so their hook slots are stable across the loading /
    // redirecting / authed renders below.
    let _csrf = crate::csrf::provide_csrf();
    let navigator = use_navigator();

    // Everything below the fetch lives in `AuthGate`, which takes the resolved
    // state as a `ReadSignal` — see its doc for why that split exists (T-BL5).
    rsx! {
        AuthGate {
            state: user_resource.value(),
            on_redirect: move |_| {
                navigator.replace(Route::Login {});
            },
            // The protected subtree, passed in rather than hard-coded, so
            // `AuthGate` can be rendered in a test without a `Router` — see
            // its doc.
            crate::components::shell::AppShell {
                crate::app::RouteTitle {}
                Outlet::<Route> {}
            }
        }
    }
}

/// The guard's actual decision, separated from the fetch that feeds it.
///
/// **Why this is its own component** (T-BL5). The redirect machinery below is
/// not boilerplate; it is a *fix*, and its own comment records the bug it was
/// written for. While it lived inside `RequireAuth` next to
/// `use_resource(current_user)`, the only way to exercise it was to run the
/// real server function, which has no request context in a test — so the fix
/// was protected by prose and nothing else. Taking the state as a
/// `ReadSignal` makes it drivable: a test can flip anon → authed → anon and
/// watch what the effect does.
///
/// `on_redirect` rather than calling the navigator directly, for the same
/// reason: `use_navigator` needs a `Router`, and a test wanting to *count*
/// redirects should not have to infer them from rendered routes. `children`
/// likewise — hard-coding `Outlet` would make the authed leg unrenderable
/// outside a `Router`, which is exactly the leg the anon -> authed -> anon
/// sequence has to pass through.
#[component]
fn AuthGate(
    state: ReadSignal<AuthState>,
    on_redirect: EventHandler<()>,
    children: Element,
) -> Element {
    // Still resolving: render a neutral shell and do nothing else yet. This
    // is the one state the server and a freshly-hydrating client can ever
    // agree on, since neither has the fetch result yet — deciding
    // authed-vs-anon here (before the fetch resolves) would treat "unknown"
    // as "anonymous" and could bounce an already-authenticated user to
    // `/login` on every load.
    //
    // Unconditional (Minor 2, final whole-branch review): this used to sit
    // inside the `if redirect_if_anon(&user)` block below, so the hook was
    // only ever invoked while anon. No panic today — it's tail-appended, so
    // the branch never disturbed another hook's slot index — but its body
    // captured a plain `bool` computed once outside the closure, which
    // Dioxus cannot track as a dependency; an anon -> authed -> anon
    // sequence would leave the stale first-run body in place and never
    // re-fire the redirect. Reading `state()` *inside* the closure makes it a
    // tracked signal read, so the effect reruns on every change to the
    // resolved value, not just once at creation.
    //
    // Both halves are now pinned by
    // `tests::the_redirect_effect_refires_on_every_change_to_the_auth_state`.
    use_effect(move || {
        if should_redirect(state()) {
            on_redirect.call(());
        }
    });

    let Some(result) = state() else {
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

    rsx! { {children} }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **T-BL5, rendered.** The pure predicate above says the guard should not
    /// redirect while pending; this says what it actually PUTS ON SCREEN then
    /// — a neutral shell, and specifically not the protected route.
    ///
    /// `rebuild_in_place` renders one pass, and `use_resource` cannot have
    /// resolved in it, so this is exactly the first-paint state the server
    /// emits and a hydrating client must agree with.
    #[test]
    fn the_guard_renders_a_neutral_shell_while_the_auth_check_is_pending() {
        let html = crate::testing::render_route("/trading");
        assert!(html.contains("Loading…"), "{html}");
        assert!(
            !html.contains("Order ticket"),
            "protected content must not render on an unresolved auth check: {html}"
        );
        assert!(!html.contains("Positions — account-wide"), "{html}");
    }

    /// **T-BL5, closed.** Drives the real `AuthGate` through a live signal
    /// across anon -> authed -> anon and counts redirects.
    ///
    /// That sequence is the one the comment on the effect names. Both halves
    /// of the original bug fail here: with the effect back inside an `if`, or
    /// capturing a `bool` computed outside the closure, the stale first-run
    /// body stays in place and the **second** anon never redirects — a session
    /// that has expired keeps rendering protected content. The count must
    /// reach 2, not 1.
    ///
    /// Two harness details were load-bearing and are worth knowing before
    /// editing this: `crate::testing::settle` must call `process_events`
    /// *before* the render as well as after (it is what drains the effect
    /// queue, and it returns early while a scope is still dirty), and
    /// `AuthGate` takes its protected subtree as `children` so this test does
    /// not have to stand up a `Router` just to render the authed leg.
    #[test]
    fn the_redirect_effect_refires_on_every_change_to_the_auth_state() {
        use std::cell::RefCell;
        use std::rc::Rc;

        #[derive(Props, Clone)]
        struct HarnessProps {
            /// Set by the harness on its first render so the test can drive
            /// the signal from outside the dom. A `Signal` cannot be created
            /// before the `VirtualDom` that owns it exists, so it has to be
            /// handed back rather than passed in.
            handle: Rc<RefCell<Option<Signal<AuthState>>>>,
            redirects: Rc<RefCell<usize>>,
        }
        impl PartialEq for HarnessProps {
            fn eq(&self, _: &Self) -> bool {
                // Stable: the harness's own props never change. Updates reach
                // `AuthGate` through the signal, which is the thing under test.
                true
            }
        }

        #[allow(non_snake_case)]
        fn Harness(props: HarnessProps) -> Element {
            let state = use_hook(|| {
                // Owned by ROOT, not by this scope: the test holds the handle
                // across renders, and a signal owned by a scope that re-renders
                // can be dropped out from under it.
                let sig = Signal::new_in_scope(None, ScopeId::ROOT);
                *props.handle.borrow_mut() = Some(sig);
                sig
            });
            let redirects = props.redirects.clone();
            rsx! {
                AuthGate {
                    state: ReadSignal::from(state),
                    on_redirect: move |_| *redirects.borrow_mut() += 1,
                    div { "protected" }
                }

            }
        }

        let handle = Rc::new(RefCell::new(None));
        let redirects = Rc::new(RefCell::new(0usize));
        let mut dom = VirtualDom::new_with_props(
            Harness,
            HarnessProps {
                handle: handle.clone(),
                redirects: redirects.clone(),
            },
        );
        dom.rebuild_in_place();
        // `render_*` only QUEUES effects; see `crate::testing::settle`.
        crate::testing::settle(&mut dom);
        assert_eq!(*redirects.borrow(), 0, "pending must not redirect");

        let signal = handle.borrow().expect("the harness publishes its signal");
        let anon = || Some(Ok(None));
        let authed = || -> AuthState {
            Some(Ok(Some(UserView {
                username: "alice".to_string(),
                role: "admin".to_string(),
            })))
        };

        // anon -> redirect #1
        dom.in_runtime(|| signal.clone().set(anon()));
        crate::testing::settle(&mut dom);
        assert_eq!(*redirects.borrow(), 1, "an anon state must redirect");

        // authed -> no further redirect, and the render follows.
        dom.in_runtime(|| signal.clone().set(authed()));
        crate::testing::settle(&mut dom);
        assert_eq!(*redirects.borrow(), 1, "an authed state must not redirect");

        // anon AGAIN -> redirect #2. THIS is the property the original comment
        // is about: with the effect inside an `if`, or capturing a `bool`
        // computed outside the closure, the stale first-run body stays in
        // place and this never fires -- an expired session keeps rendering
        // protected content.
        dom.in_runtime(|| signal.clone().set(anon()));
        crate::testing::settle(&mut dom);
        assert_eq!(
            *redirects.borrow(),
            2,
            "the effect must re-fire when the auth state changes back to anon"
        );
    }

    #[test]
    fn anonymous_user_is_redirected() {
        assert!(redirect_if_anon(&None));
    }

    /// **T-BL5.** The pending state is not the anonymous state. Collapsing
    /// them bounces an authenticated operator to `/login` on every load, and
    /// breaks the SSR/hydration agreement the guard depends on.
    #[test]
    fn a_pending_auth_check_does_not_redirect() {
        assert!(!should_redirect(None));
    }

    /// ...but a real answer that we could not establish a session does, and a
    /// transport error counts as one. Fail closed: never render protected
    /// content on an unresolved auth check.
    #[test]
    fn an_answered_check_redirects_unless_it_names_a_user() {
        assert!(should_redirect(Some(Ok(None))));
        assert!(should_redirect(Some(Err(ServerFnError::new("boom")))));
        assert!(!should_redirect(Some(Ok(Some(UserView {
            username: "alice".to_string(),
            role: "admin".to_string(),
        })))));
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
