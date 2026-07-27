//! Client-side auth guard. web-ui makes no auth decisions of its own here
//! either — `current_user` is a proxy to core-api's `GET /auth/me`; this
//! module only reacts to whether that call came back with a user, and
//! redirects to `/login` when it didn't.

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
    let user_resource = use_server_future(current_user)?;
    let navigator = use_navigator();

    let user: Option<UserView> = match user_resource() {
        Some(Ok(user)) => user,
        _ => None,
    };

    if redirect_if_anon(&user) {
        use_effect(move || {
            navigator.replace(Route::Login {});
        });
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
