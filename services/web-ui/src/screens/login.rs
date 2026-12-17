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

use crate::api::{login, remember_secs, setup_required, LoginOutcome};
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

/// The "Keep me signed in" label, with the length core-api will actually give.
pub(crate) fn remember_label(secs: i64) -> String {
    let plural = |n: i64, unit: &str| format!("{n} {unit}{}", if n == 1 { "" } else { "s" });
    if secs % 86_400 == 0 {
        format!("Keep me signed in for {}", plural(secs / 86_400, "day"))
    } else if secs % 3_600 == 0 {
        format!("Keep me signed in for {}", plural(secs / 3_600, "hour"))
    } else {
        "Keep me signed in".to_string()
    }
}

/// The opt-in box. Unticked unless the operator ticks it, and carries no
/// `value` attribute (a ticked box submits the browser's default, "on").
#[component]
fn RememberMe(secs: i64) -> Element {
    rsx! {
        label { class: "flex items-center gap-2 text-sm text-slate-700", r#for: "login-remember",
            input {
                r#type: "checkbox",
                class: "h-4 w-4 accent-brand",
                id: "login-remember",
                name: "remember",
            }
            "{remember_label(secs)}"
        }
    }
}

#[component]
pub fn Login() -> Element {
    // A fresh deployment has no account to sign in to: say so and link to the
    // first-run wizard. Only `Ok(true)` shows it; an error or a pending check
    // shows the ordinary form alone.
    let needs_setup = use_resource(|| async move { setup_required().await });
    // Shown only once core-api says the option is on, and for how long.
    let remember_for = use_resource(|| async move { remember_secs().await });
    let remember_offer = match &*remember_for.read() {
        Some(Ok(Some(secs))) => Some(*secs),
        _ => None,
    };
    let mut error = use_signal(|| None::<String>);
    let mut submitting = use_signal(|| false);
    let navigator = use_navigator();
    // False in the server render and the first client render (so hydration
    // matches), true once this component's effects run in the browser.
    // Until then the onsubmit handler below does not exist, so a submit
    // would go to the browser instead; the button stays disabled, and an
    // HTML form whose default button is disabled does not submit on Enter.
    let mut hydrated = use_signal(|| false);
    use_effect(move || hydrated.set(true));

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
        // A ticked checkbox is in the form data; an unticked one is absent.
        let remember = !field(&evt, "remember").is_empty();

        async move {
            let outcome = login(username, password, totp, remember).await;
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
        document::Title { "Sign in · Capybara" }
        div { class: "min-h-screen flex items-center justify-center bg-slate-50",
            form {
                class: "w-full max-w-sm space-y-4 rounded-xl border border-slate-200 bg-white p-6",
                // Belt and braces with the disabled button: should a native
                // submit ever happen, it carries the password in a request
                // body, never in the URL, history or an access log.
                method: "post",
                onsubmit: on_submit,
                h1 { class: "flex items-center gap-2 text-2xl font-bold tracking-tight text-slate-900",
                    Icon { icon: LdLock, width: 20, height: 20 }
                    "Sign in"
                }
                if let Some(msg) = error() {
                    p { class: "text-sm text-red-700", role: "alert", "{msg}" }
                }
                div {
                    label { class: "block text-sm font-medium text-slate-700", r#for: "login-username", "Username" }
                    input {
                        class: "mt-1 block w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-slate-900",
                        id: "login-username",
                        name: "username",
                        autocomplete: "username",
                    }
                }
                div {
                    label { class: "block text-sm font-medium text-slate-700", r#for: "login-password", "Password" }
                    input {
                        r#type: "password",
                        class: "mt-1 block w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-slate-900",
                        id: "login-password",
                        name: "password",
                        autocomplete: "current-password",
                    }
                }
                div {
                    label { class: "block text-sm font-medium text-slate-700", r#for: "login-totp", "Authenticator code (optional)" }
                    input {
                        class: "mt-1 block w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-slate-900",
                        id: "login-totp",
                        name: "totp",
                        autocomplete: "one-time-code",
                    }
                }
                if let Some(secs) = remember_offer {
                    RememberMe { secs }
                }
                button {
                    r#type: "submit",
                    disabled: submitting() || !hydrated(),
                    class: "w-full min-h-10 rounded-lg bg-brand py-2 font-semibold text-on-brand hover:opacity-90 disabled:opacity-50",
                    "Sign in"
                }
                // W-BL3: a discovery path for someone facing a fresh
                // deployment. The first-run wizard (`/setup`) replaced the
                // curl runbook; the link appears only while core-api reports
                // zero accounts.
                if matches!(&*needs_setup.read(), Some(Ok(true))) {
                    p { class: "mt-4 text-center text-sm text-slate-700",
                        "No account exists yet. "
                        Link { to: Route::Setup {}, class: "font-semibold text-brand-strong underline", "Set up the first account" }
                    }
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
    fn a_submit_before_hydration_cannot_put_the_password_in_a_url() {
        // Security review, 2026-10-08: before the WASM handler exists, a
        // native submit was a GET to /login?username=…&password=….
        let html = render_route("/login");
        assert!(html.contains("method=\"post\""), "{html}");
        let button = &html[html.find("type=\"submit\"").expect("submit button")..];
        let button = &button[..button.find('>').expect("tag end")];
        assert!(
            button.contains("disabled"),
            "server-rendered submit must be disabled: {button}"
        );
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
    fn the_remember_label_names_the_length_core_api_will_give() {
        assert_eq!(remember_label(2_592_000), "Keep me signed in for 30 days");
        assert_eq!(remember_label(86_400), "Keep me signed in for 1 day");
        assert_eq!(remember_label(43_200), "Keep me signed in for 12 hours");
        assert_eq!(remember_label(90), "Keep me signed in");
    }

    #[test]
    fn the_remember_box_is_opt_in_and_named_for_the_form_reader() {
        let html = crate::testing::render(RememberMe, RememberMeProps { secs: 2_592_000 });
        assert!(html.contains("type=\"checkbox\""), "{html}");
        assert!(html.contains("name=\"remember\""), "{html}");
        assert!(html.contains("Keep me signed in for 30 days"), "{html}");
        assert!(
            !html.contains("checked"),
            "never ticked for the operator: {html}"
        );
        assert!(!html.contains("value="), "{html}");
    }

    #[test]
    fn the_setup_screen_renders_without_a_session() {
        // /setup is public like /login: a fresh deployment has no session.
        let html = render_route("/setup");
        assert!(html.contains("First-time setup"), "{html}");
    }
}
