//! The login screen: collects username/password/optional TOTP and forwards
//! them to core-api via the `login` server-function proxy. The password
//! (and TOTP code) are read straight out of the submitted form at submit
//! time and moved into the network call — neither is ever placed in a
//! `use_signal` that outlives the submit handler.

use dioxus::prelude::*;
use dioxus_free_icons::icons::ld_icons::LdLock;
use dioxus_free_icons::Icon;

use crate::api::login;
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
            Ok(true) => {
                // Fixed, in-app route only — never a URL derived from user
                // input, so there is no open-redirect surface here.
                navigator.push(Route::Leaderboard {});
            }
            Ok(false) => error.set(Some("Invalid username, password, or code.".to_string())),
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
            }
        }
    }
}
