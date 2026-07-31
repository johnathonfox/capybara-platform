//! Small, reusable rsx components + pure styling helpers for web-ui.
//!
//! No headless component library is used here (spike finding, Task 1): SP1's
//! screens are a table + a form, built with plain rsx + Tailwind utility
//! classes. This module holds that plain-rsx styling glue. Icons come from
//! `dioxus-free-icons` and are used directly in the screens (e.g. the login
//! header).

use dioxus::prelude::*;

use crate::app::Route;
use crate::csrf::use_csrf_token;

pub mod capabilities;
pub mod chart;
pub mod order_ticket;
pub mod positions_panel;

/// Shared top nav for authed screens (Dashboard, Leaderboard): a link to
/// each so a user landing on either can reach the other in one click, plus
/// the deployment badge (paper/live), who is signed in, a Sign out control,
/// and a full-width banner when trading is disarmed.
///
/// Two independent `use_resource` calls feed this component:
/// `use_resource(capabilities)` (the mode badge, the disarmed banner, and
/// the `admin_available` gate on the Panic link — one fetch, three
/// derivations) and `use_resource(current_user)` (username/role, and the
/// CSRF token `on_sign_out` below needs). This is the same fetch
/// `RequireAuth` (`crate::auth`) already performs to decide whether to
/// render this tree at all — mounting a second, independent instance here is
/// a deliberate duplication, not an oversight: Dioxus resources are not
/// shared across component instances, and `NavHeader` has no way to reach
/// into `RequireAuth`'s resource from inside the `Outlet` it wraps.
///
/// Uses `use_resource`, not `use_server_future`, for both: `NavHeader` is
/// mounted inside every `RequireAuth`-guarded screen, and stacking its
/// suspense with the guard's and the screen's own hits a Dioxus 0.7.9
/// fullstack hydration bug (see the doc comment on `crate::auth::
/// RequireAuth`) that leaves the page permanently non-interactive after a
/// fresh load. `use_resource` never suspends, so this always resolves after
/// hydration rather than reusing an SSR-computed value — acceptable here for
/// the same reason it's acceptable in the auth guard.
///
/// The banner is rendered here, as a sibling *below* `<nav>`, rather than
/// inside `capabilities::ModeBadge` (which sits inside a `flex` row via
/// `span { class: "ml-auto" }`): a `w-full` element emitted from inside that
/// row would resolve against the content-sized flex item, not the page,
/// rendering as a narrow column instead of a full-width bar — see
/// `ModeBadge`'s doc. `disarmed_notice` is the single source of truth for
/// the banner text; this component only decides where it renders.
#[component]
pub fn NavHeader() -> Element {
    let caps = use_resource(crate::api::capabilities);
    let view = caps().and_then(|r| r.ok());
    let mode = view.as_ref().map(|v| v.mode.clone());
    let submit_enabled = view.as_ref().map(|v| v.submit_enabled);
    // Fails closed, same as `AdminPanic`'s own route-level check: a still-
    // loading or errored fetch (`view` is `None`) must not show the nav
    // entry, since that would be granting visible access to a destructive
    // account-wide action before we can confirm the operator is an admin.
    let admin_available = view.as_ref().is_some_and(|v| v.admin_available);

    let user_res = use_resource(crate::api::current_user);
    let user_view = user_res().and_then(|r| r.ok()).flatten();

    let csrf = use_csrf_token();
    let navigator = use_navigator();
    let mut signing_out = use_signal(|| false);
    let mut logout_error = use_signal(|| Option::<String>::None);

    // The click handler. Sets `signing_out` synchronously, before the
    // `spawn`, so a second click landing before the first re-render lands
    // sees `disabled` was already requested — `disabled:` itself only takes
    // effect after a re-render (same caveat `AdminPanic`'s fire-button doc
    // notes), but a repeat call here is harmless: core-api's logout deletes
    // a session row that may already be gone, and still answers 204.
    let sign_out_csrf = csrf.clone();
    let on_sign_out = move |_| {
        signing_out.set(true);
        logout_error.set(None);
        let token = sign_out_csrf.clone();
        spawn(async move {
            // After a successful logout, navigate to `/login` -- never just
            // clear local state. The session cookie is `HttpOnly`, so only
            // core-api can invalidate it (`crate::api::logout`'s doc); a
            // client-side-only "logout" would leave a live session behind a
            // screen that claims otherwise. A failed logout (non-2xx, or
            // core-api unreachable) must not pretend to succeed either --
            // report it and stay put, so nobody walks away from a shared
            // machine believing a session ended when it did not.
            match crate::api::logout(token).await {
                Ok(true) => {
                    navigator.push(Route::Login {});
                    // No `signing_out`/`logout_error` reset here: this scope
                    // is about to be torn down by the navigation, and
                    // resetting first would only flicker the disabled state
                    // for one frame before unmount.
                }
                Ok(false) => {
                    signing_out.set(false);
                    logout_error.set(Some(
                        "Sign out was not confirmed by the server. You are still signed in."
                            .to_string(),
                    ));
                }
                Err(_) => {
                    signing_out.set(false);
                    logout_error.set(Some(
                        "Could not reach the server to sign out. You are still signed in."
                            .to_string(),
                    ));
                }
            }
        });
    };

    rsx! {
        nav { class: "flex items-center gap-4 border-b border-slate-200 bg-white px-6 py-3 text-sm font-medium text-slate-600",
            Link { to: Route::Dashboard {}, class: "hover:text-slate-900", "Dashboard" }
            Link { to: Route::Leaderboard {}, class: "hover:text-slate-900", "Leaderboard" }
            Link { to: Route::Trading {}, class: "hover:text-slate-900", "Trading" }
            // Not capability-gated, unlike the Panic entry below: `/factory`
            // is read-only (`GET /strategies` and friends behind
            // `require_auth`), the same posture as Leaderboard/Trading's own
            // nav entries.
            Link { to: Route::StrategyFactory {}, class: "hover:text-slate-900", "Factory" }
            if admin_available {
                Link {
                    to: Route::AdminPanic {},
                    class: "font-semibold text-red-700 hover:text-red-900",
                    "Panic"
                }
            }
            span { class: "ml-auto flex items-center gap-4",
                if let Some(u) = &user_view {
                    span { class: "text-slate-500", "{u.username} ({u.role})" }
                }
                button {
                    r#type: "button",
                    disabled: signing_out(),
                    class: "font-medium text-slate-600 hover:text-slate-900 disabled:opacity-50",
                    onclick: on_sign_out,
                    if signing_out() { "Signing out…" } else { "Sign out" }
                }
                capabilities::ModeBadge { mode }
            }
        }
        if let Some(notice) = capabilities::disarmed_notice(submit_enabled) {
            div {
                class: "w-full bg-amber-50 px-6 py-2 text-sm text-amber-900",
                role: "status",
                "{notice}"
            }
        }
        if let Some(err) = logout_error() {
            div {
                class: "w-full bg-red-50 px-6 py-2 text-sm text-red-900",
                role: "alert",
                "{err}"
            }
        }
    }
}

/// Row emphasis class for a leaderboard rank: top-3 get a highlight.
pub fn rank_row_class(rank: Option<u32>) -> &'static str {
    match rank {
        Some(1) => "bg-amber-100 font-semibold",
        Some(2) | Some(3) => "bg-amber-50",
        Some(_) => "",
        None => "text-slate-400 italic", // unranked (no backtest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn top_ranks_and_unranked_get_distinct_classes() {
        assert!(rank_row_class(Some(1)).contains("font-semibold"));
        assert_ne!(rank_row_class(Some(2)), rank_row_class(Some(1)));
        assert!(rank_row_class(None).contains("italic"));
        assert_eq!(rank_row_class(Some(9)), "");
    }
}
