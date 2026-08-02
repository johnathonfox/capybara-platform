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

#[component]
pub fn Login() -> Element {
    let mut error = use_signal(|| None::<String>);
    let mut submitting = use_signal(|| false);
    let navigator = use_navigator();

    let on_submit = move |evt: FormEvent| async move {
        // MUST be the first statement, and MUST precede the first `.await`.
        // Dioxus 0.7.9 polls an async event handler once synchronously
        // (`now_or_never`, dioxus-core-0.7.9/src/events.rs:336-348); only the
        // work done in that first synchronous slice can still cancel the
        // browser's default action. Without this the form natively submits as
        // a GET to the current URL — putting the password and TOTP code in the
        // address bar, browser history, and any access log in front of web-ui.
        // The rsx `prevent_default` *attribute* is a deprecated no-op in 0.7.9
        // (dioxus-html-0.7.9/src/attribute_groups.rs:219-221), so this method
        // call on the event is the only thing that works.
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

        let outcome = login(username, password, totp).await;
        submitting.set(false);

        match outcome {
            Ok(LoginOutcome::Success) => {
                // Fixed, in-app route only — never a URL derived from user
                // input, so there is no open-redirect surface here.
                navigator.push(Route::Leaderboard {});
            }
            Ok(LoginOutcome::Invalid) => {
                error.set(Some("Invalid username, password, or code.".to_string()))
            }
            // W-BL2. The password was right; enrollment was never finished.
            // Names the runbook because it is now the only path that
            // completes enrollment — the `/setup` wizard went away in SP5.
            Ok(LoginOutcome::MfaIncomplete) => error.set(Some(
                "This account has not finished authenticator enrollment. \
                 See docs/runbooks/operator-bootstrap.md, step 5."
                    .to_string(),
            )),
            Ok(LoginOutcome::RateLimited) => error.set(Some(
                "Too many attempts. Wait a moment and try again.".to_string(),
            )),
            Err(_) => error.set(Some(
                "Could not reach the server. Please try again.".to_string(),
            )),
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
