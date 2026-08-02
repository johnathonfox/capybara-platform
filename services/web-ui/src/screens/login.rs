//! The login screen: collects username/password/optional TOTP and forwards
//! them to core-api via the `login` server-function proxy. The password
//! (and TOTP code) are read straight out of the submitted form at submit
//! time and moved into the network call — neither is ever placed in a
//! `use_signal` that outlives the submit handler.
//!
//! The submit handler calls `evt.prevent_default()` as its first statement.
//! That is load-bearing, not decorative: without it the browser's native
//! form submission puts the password and TOTP code in the URL. See the
//! comment on the handler before moving or reordering that line.

use dioxus::prelude::*;
use dioxus_free_icons::icons::ld_icons::LdLock;
use dioxus_free_icons::Icon;

use crate::api::{login, LoginOutcome};
use crate::app::Route;

fn field(data: &FormData, name: &str) -> String {
    match data.get_first(name) {
        Some(FormValue::Text(s)) => s,
        _ => String::new(),
    }
}

/// What a finished `login` call should do to the screen. Pure, so the mapping
/// — including which copy each outcome gets — is unit-tested rather than
/// inferred from a rendered page (T-BL6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoginResult {
    /// Signed in. The caller navigates; this type deliberately does not carry
    /// a route, so no server-supplied value can ever become one.
    Navigate,
    /// Stay on the screen and show this. Always a `&'static str` — never an
    /// interpolated server string.
    Message(&'static str),
}

/// The mapping. Exhaustive on purpose: a new [`LoginOutcome`] variant must be
/// given copy here rather than defaulting into a catch-all that would tell the
/// operator the wrong thing about why they are not signed in.
pub(crate) fn login_result(outcome: Result<LoginOutcome, ServerFnError>) -> LoginResult {
    match outcome {
        Ok(LoginOutcome::Success) => LoginResult::Navigate,
        Ok(LoginOutcome::Invalid) => LoginResult::Message("Invalid username, password, or code."),
        // W-BL2. The password was right; enrollment was never finished. Names
        // the runbook because it is now the only path that completes
        // enrollment — the `/setup` wizard went away in SP5.
        Ok(LoginOutcome::MfaIncomplete) => LoginResult::Message(
            "This account has not finished authenticator enrollment. \
             See docs/runbooks/operator-bootstrap.md, step 5.",
        ),
        Ok(LoginOutcome::RateLimited) => {
            LoginResult::Message("Too many attempts. Wait a moment and try again.")
        }
        Err(_) => LoginResult::Message("Could not reach the server. Please try again."),
    }
}

#[component]
pub fn Login() -> Element {
    let mut error = use_signal(|| None::<String>);
    let mut submitting = use_signal(|| false);
    let navigator = use_navigator();

    // **The synchronous half is a SEPARATE closure body from the async half,
    // and that is the whole security fix** (T-BL6).
    //
    // `evt.prevent_default()` must run before the handler's first `.await`.
    // Dioxus 0.7.9 polls an async event handler once synchronously
    // (`now_or_never`, dioxus-core-0.7.9/src/events.rs:336-348); only the work
    // done in that first synchronous slice can still cancel the browser's
    // default action. Without it the form natively submits as a GET to the
    // current URL — putting the **password and TOTP code in the address bar,
    // browser history, and every access log in front of web-ui**. The rsx
    // `prevent_default` *attribute* is a deprecated no-op in 0.7.9
    // (dioxus-html-0.7.9/src/attribute_groups.rs:219-221), so this method call
    // on the event is the only thing that works.
    //
    // This used to be one `async move` block whose first statement was the
    // call, protected by a comment asking the next reader not to reorder it.
    // Now the sync body has no `.await` available *at all* — awaits can only
    // appear inside the `async move` block it returns — so "an await slipped
    // in front of prevent_default" is not a mistake this code can express.
    // Reading the credentials out of the form is in the same synchronous slice
    // for the same reason: `evt`'s data must be taken before the future is
    // handed off.
    let on_submit = move |evt: FormEvent| {
        evt.prevent_default();
        error.set(None);
        submitting.set(true);

        let username = field(&evt, "username");
        let password = field(&evt, "password");
        let totp_raw = field(&evt, "totp");
        let totp = if totp_raw.is_empty() {
            None
        } else {
            Some(totp_raw)
        };

        async move {
            let outcome = login(username, password, totp).await;
            submitting.set(false);
            match login_result(outcome) {
                LoginResult::Navigate => {
                    // Fixed, in-app route only — never a URL derived from user
                    // input, so there is no open-redirect surface here.
                    navigator.push(Route::Leaderboard {});
                }
                LoginResult::Message(msg) => error.set(Some(msg.to_string())),
            }
        }
    };

    rsx! {
        div { class: "min-h-screen flex items-center justify-center bg-slate-50",
            form {
                class: "w-full max-w-sm space-y-4 rounded-md bg-white p-6 shadow-md",
                onsubmit: on_submit,
                h1 { class: "flex items-center gap-2 text-xl font-semibold text-slate-800",
                    Icon { icon: LdLock, width: 20, height: 20 }
                    "Sign in"
                }
                if let Some(msg) = error() {
                    p { class: "text-sm text-red-600", "{msg}" }
                }
                div {
                    label { class: "block text-sm font-medium text-slate-700", "Username" }
                    input {
                        class: "mt-1 block w-full rounded-md border border-slate-300 px-3 py-2",
                        name: "username",
                        autocomplete: "username",
                    }
                }
                div {
                    label { class: "block text-sm font-medium text-slate-700", "Password" }
                    input {
                        r#type: "password",
                        class: "mt-1 block w-full rounded-md border border-slate-300 px-3 py-2",
                        name: "password",
                        autocomplete: "current-password",
                    }
                }
                div {
                    label { class: "block text-sm font-medium text-slate-700", "Authenticator code (optional)" }
                    input {
                        class: "mt-1 block w-full rounded-md border border-slate-300 px-3 py-2",
                        name: "totp",
                        autocomplete: "one-time-code",
                    }
                }
                button {
                    r#type: "submit",
                    disabled: submitting(),
                    class: "w-full rounded-md bg-amber-100 py-2 font-semibold text-slate-700 hover:bg-amber-200",
                    "Sign in"
                }
                // W-BL3. React's login screen carried "First run? Set up an
                // account", pointing at the `/setup` wizard. SP5 deleted that
                // wizard and replaced it with a runbook, and the runbook links
                // forward to this screen — but nothing linked back, leaving no
                // discovery path at all for someone facing a fresh deployment.
                // Deliberately not a `Link`: the runbook is a file in the
                // repository, not a route, so there is no route to offer.
                p { class: "mt-4 text-center text-xs text-slate-500",
                    "First run? No account exists until an operator is bootstrapped — see "
                    code { class: "rounded bg-slate-100 px-1", "docs/runbooks/operator-bootstrap.md" }
                    "."
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::render_route;

    #[test]
    fn every_outcome_maps_to_its_own_copy_and_only_success_navigates() {
        assert_eq!(
            login_result(Ok(LoginOutcome::Success)),
            LoginResult::Navigate
        );

        let messages = [
            login_result(Ok(LoginOutcome::Invalid)),
            login_result(Ok(LoginOutcome::MfaIncomplete)),
            login_result(Ok(LoginOutcome::RateLimited)),
            login_result(Err(ServerFnError::new("boom"))),
        ];
        for m in &messages {
            assert!(
                matches!(m, LoginResult::Message(_)),
                "only Success may navigate: {m:?}"
            );
        }
        // Distinct copy for each: collapsing any two would tell the operator
        // the wrong thing about why they are not signed in. W-BL2 was exactly
        // this defect -- 403 and 429 used to share `Invalid`'s message.
        let texts: Vec<&str> = messages
            .iter()
            .map(|m| match m {
                LoginResult::Message(s) => *s,
                LoginResult::Navigate => unreachable!(),
            })
            .collect();
        for i in 0..texts.len() {
            for j in (i + 1)..texts.len() {
                assert_ne!(texts[i], texts[j], "outcome copy must be distinct");
            }
        }
    }

    #[test]
    fn an_incomplete_enrollment_points_at_the_runbook() {
        // W-BL2's other half: the runbook is the ONLY path that completes
        // enrollment since SP5 deleted `/setup`, and its step 5 is what a 403
        // is telling the reader to go back to.
        let LoginResult::Message(msg) = login_result(Ok(LoginOutcome::MfaIncomplete)) else {
            panic!("must be a message");
        };
        assert!(msg.contains("operator-bootstrap.md"), "{msg}");
    }

    #[test]
    fn a_transport_error_does_not_read_as_a_rejected_credential() {
        // "Could not reach the server" and "Invalid username, password, or
        // code" send the operator to completely different places. An `Err`
        // says nothing about whether the credentials were right.
        let LoginResult::Message(msg) = login_result(Err(ServerFnError::new("boom"))) else {
            panic!("must be a message");
        };
        assert!(!msg.to_lowercase().contains("invalid"), "{msg}");
        assert!(msg.to_lowercase().contains("could not reach"), "{msg}");
    }

    /// T-BL1's harness on the one screen whose failure cannot be routed
    /// around. This does **not** exercise the submit handler — see
    /// `crate::testing`'s module doc — but it pins the form's shape, and the
    /// three `name` attributes are what `field()` reads by.
    #[test]
    fn the_form_renders_its_three_named_fields_and_a_submit_button() {
        let html = render_route("/login");
        for name in ["username", "password", "totp"] {
            assert!(
                html.contains(&format!("name=\"{name}\"")),
                "missing field {name}: {html}"
            );
        }
        assert!(html.contains("type=\"password\""), "{html}");
        assert!(html.contains("Sign in"), "{html}");
    }

    #[test]
    fn no_credential_is_ever_rendered_into_the_markup() {
        // The module doc's rule, checked rather than asserted in prose: the
        // password and TOTP are read out of the submitted form and moved into
        // the network call, never into a signal that outlives the handler and
        // never into a `value:` attribute that would put them in the DOM.
        let html = render_route("/login");
        assert!(
            !html.contains("value="),
            "no input on this form may carry a rendered value: {html}"
        );
    }

    #[test]
    fn the_runbook_pointer_is_on_the_screen() {
        // W-BL3: the only discovery path for someone facing a fresh
        // deployment, since the runbook links forward to /login and nothing
        // linked back.
        let html = render_route("/login");
        assert!(html.contains("operator-bootstrap.md"), "{html}");
    }
}
