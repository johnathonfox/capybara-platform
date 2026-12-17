//! First-run setup: creates the single operator account (CLAUDE.md principle
//! #9) and enrols its authenticator, for a deployment with no accounts yet.
//! Replaces the curl runbook for the common case
//! (`docs/runbooks/operator-bootstrap.md` remains for recovery).
//!
//! Two steps, both proxied to core-api, which alone decides anything:
//! 1. username + password -> `POST /auth/setup`, which answers with the TOTP
//!    secret; web-ui renders it as a QR code plus the base32 text.
//! 2. password again + the current code -> `POST /auth/mfa/confirm`.
//!
//! The password is read out of the submitted form and moved into the network
//! call, exactly as on the login screen; it never lives in a signal, which is
//! why step 2 asks for it again rather than remembering it. `prevent_default`
//! is the first statement of each sync handler for the same reason as
//! `screens::login` (otherwise the browser submits the form as a GET and the
//! password lands in the URL).
//!
//! The screen offers setup only while core-api reports zero accounts; once one
//! exists, `POST /auth/setup` answers 409 and this screen sends the operator to
//! sign in instead.

use dioxus::prelude::*;
use dioxus_free_icons::icons::ld_icons::LdKeyRound;
use dioxus_free_icons::Icon;

use crate::api::{confirm_account, setup_account, setup_required, ConfirmOutcome, SetupOutcome};
use crate::app::Route;

fn field(data: &FormData, name: &str) -> String {
    match data.get_first(name) {
        Some(FormValue::Text(s)) => s,
        _ => String::new(),
    }
}

#[derive(Clone, PartialEq)]
enum Step {
    Account,
    Enroll {
        username: String,
        qr_svg: String,
        secret: String,
    },
    Done,
}

/// Validation of step 1 before anything is sent. Pure, so it is unit-tested.
pub(crate) fn account_problem(
    username: &str,
    password: &str,
    confirm: &str,
) -> Option<&'static str> {
    if username.trim().is_empty() {
        Some("Choose a username.")
    } else if password.chars().count() < 12 {
        Some("Use a password of at least 12 characters.")
    } else if password != confirm {
        Some("The two passwords do not match.")
    } else {
        None
    }
}

/// Copy for each step-1 outcome. `None` means "advance".
pub(crate) fn setup_message(outcome: &Result<SetupOutcome, ServerFnError>) -> Option<&'static str> {
    match outcome {
        Ok(SetupOutcome::Created { .. }) => None,
        Ok(SetupOutcome::AlreadySetUp) => Some("An account already exists. Sign in instead."),
        Ok(SetupOutcome::RateLimited) => Some("Too many attempts. Wait a minute and try again."),
        Ok(SetupOutcome::Rejected) => Some("The server rejected that username or password."),
        Err(_) => Some("Could not reach the server. Please try again."),
    }
}

/// Copy for each step-2 outcome. `None` means "done".
pub(crate) fn confirm_message(
    outcome: &Result<ConfirmOutcome, ServerFnError>,
) -> Option<&'static str> {
    match outcome {
        Ok(ConfirmOutcome::Confirmed) => None,
        Ok(ConfirmOutcome::Invalid) => Some(
            "That password or code was not accepted. Codes change every 30 seconds; use the current one.",
        ),
        Ok(ConfirmOutcome::RateLimited) => Some("Too many attempts. Wait a minute and try again."),
        Err(_) => Some("Could not reach the server. Please try again."),
    }
}

const INPUT: &str = "mt-1 block w-full rounded-md border border-slate-300 px-3 py-2";
const BUTTON: &str =
    "w-full min-h-10 rounded-lg bg-brand py-2 font-semibold text-on-brand hover:opacity-90 disabled:opacity-50";

#[component]
pub fn Setup() -> Element {
    let status = use_resource(|| async move { setup_required().await });
    let mut step = use_signal(|| Step::Account);
    let mut error = use_signal(|| None::<String>);
    let mut busy = use_signal(|| false);

    let on_account = move |evt: FormEvent| {
        evt.prevent_default();
        error.set(None);
        let username = field(&evt, "username");
        let password = field(&evt, "password");
        let confirm = field(&evt, "confirm");
        let problem = account_problem(&username, &password, &confirm);
        async move {
            if let Some(msg) = problem {
                error.set(Some(msg.to_string()));
                return;
            }
            busy.set(true);
            let outcome = setup_account(username.trim().to_string(), password).await;
            busy.set(false);
            match (setup_message(&outcome), outcome) {
                (None, Ok(SetupOutcome::Created { qr_svg, secret })) => {
                    step.set(Step::Enroll {
                        username: username.trim().to_string(),
                        qr_svg,
                        secret,
                    });
                }
                (Some(msg), _) => error.set(Some(msg.to_string())),
                (None, _) => error.set(Some("Unexpected response.".to_string())),
            }
        }
    };

    let on_confirm = move |evt: FormEvent| {
        evt.prevent_default();
        error.set(None);
        let password = field(&evt, "password");
        let code = field(&evt, "code");
        let username = match &*step.peek() {
            Step::Enroll { username, .. } => username.clone(),
            _ => String::new(),
        };
        async move {
            busy.set(true);
            let outcome = confirm_account(username, password, code).await;
            busy.set(false);
            match confirm_message(&outcome) {
                None => step.set(Step::Done),
                Some(msg) => error.set(Some(msg.to_string())),
            }
        }
    };

    let body = match (&*status.read(), step()) {
        (_, Step::Done) => rsx! {
            p { class: "text-sm text-slate-700", "Your account is ready. Sign in with your username, password and a current authenticator code." }
            Link { to: Route::Login {}, class: "block text-center {BUTTON}", "Go to sign in" }
        },
        (
            _,
            Step::Enroll {
                qr_svg,
                secret,
                username,
            },
        ) => rsx! {
            p { class: "text-sm text-slate-700",
                "Scan this with your authenticator app (Google Authenticator, 1Password, Authy…), then enter the code it shows."
            }
            div { class: "flex justify-center", dangerous_inner_html: "{qr_svg}" }
            details { class: "text-xs text-slate-600",
                summary { "Can't scan? Enter the key manually" }
                p { class: "mt-1", "Account: " code { "{username}" } }
                p { "Key: " code { class: "break-all", "{secret}" } }
                p { "Time-based, SHA1, 6 digits, 30 seconds." }
            }
            p { class: "text-xs text-amber-700", "This code is shown once. Finish this step before leaving the page." }
            form { class: "space-y-4", method: "post", onsubmit: on_confirm,
                div {
                    label { class: "block text-sm font-medium text-slate-700", "Password (again)"
                        input { r#type: "password", class: INPUT, name: "password", autocomplete: "current-password" }
                    }
                }
                div {
                    label { class: "block text-sm font-medium text-slate-700", "Authenticator code"
                        input { class: INPUT, name: "code", autocomplete: "one-time-code", inputmode: "numeric" }
                    }
                }
                button { r#type: "submit", disabled: busy(), class: BUTTON, "Finish setup" }
            }
        },
        (Some(Ok(false)), Step::Account) => rsx! {
            p { class: "text-sm text-slate-700", "This deployment already has an account." }
            Link { to: Route::Login {}, class: "block text-center {BUTTON}", "Go to sign in" }
        },
        (Some(Err(_)), Step::Account) => rsx! {
            p { class: "text-sm text-red-600", "Could not reach the server to check whether setup is needed." }
        },
        (None, Step::Account) => rsx! { p { class: "text-sm text-slate-500", "Checking…" } },
        (Some(Ok(true)), Step::Account) => rsx! {
            p { class: "text-sm text-slate-700", "No account exists yet. Create the operator account for this deployment." }
            form { class: "space-y-4", method: "post", onsubmit: on_account,
                div {
                    label { class: "block text-sm font-medium text-slate-700", "Username"
                        input { class: INPUT, name: "username", autocomplete: "username" }
                    }
                }
                div {
                    label { class: "block text-sm font-medium text-slate-700", "Password"
                        input { r#type: "password", class: INPUT, name: "password", autocomplete: "new-password" }
                    }
                }
                div {
                    label { class: "block text-sm font-medium text-slate-700", "Confirm password"
                        input { r#type: "password", class: INPUT, name: "confirm", autocomplete: "new-password" }
                    }
                }
                button { r#type: "submit", disabled: busy(), class: BUTTON, "Create account" }
            }
        },
    };

    rsx! {
        document::Title { "Setup · Capybara" }
        div { class: "min-h-screen flex items-center justify-center bg-slate-50",
            div { class: "w-full max-w-sm space-y-4 rounded-xl border border-slate-200 bg-white p-6",
                h1 { class: "flex items-center gap-2 text-2xl font-bold tracking-tight text-slate-900",
                    Icon { icon: LdKeyRound, width: 20, height: 20 }
                    "First-time setup"
                }
                if let Some(msg) = error() {
                    p { class: "text-sm text-red-600", "{msg}" }
                }
                {body}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_one_validates_before_sending_anything() {
        assert!(account_problem("", "a-long-password!", "a-long-password!").is_some());
        assert!(account_problem("op", "short", "short").is_some());
        assert!(account_problem("op", "a-long-password!", "different-one!!").is_some());
        assert_eq!(
            account_problem("op", "a-long-password!", "a-long-password!"),
            None
        );
    }

    #[test]
    fn only_created_advances_and_each_failure_has_its_own_copy() {
        let created = Ok(SetupOutcome::Created {
            qr_svg: "<svg/>".into(),
            secret: "S".into(),
        });
        assert_eq!(setup_message(&created), None);
        let msgs = [
            setup_message(&Ok(SetupOutcome::AlreadySetUp)),
            setup_message(&Ok(SetupOutcome::RateLimited)),
            setup_message(&Ok(SetupOutcome::Rejected)),
            setup_message(&Err(ServerFnError::new("x"))),
        ];
        for (i, a) in msgs.iter().enumerate() {
            assert!(a.is_some());
            for b in &msgs[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    #[test]
    fn only_confirmed_finishes() {
        assert_eq!(confirm_message(&Ok(ConfirmOutcome::Confirmed)), None);
        assert!(confirm_message(&Ok(ConfirmOutcome::Invalid)).is_some());
        assert!(confirm_message(&Ok(ConfirmOutcome::RateLimited)).is_some());
        assert!(confirm_message(&Err(ServerFnError::new("x"))).is_some());
    }

    #[cfg(feature = "server")]
    #[test]
    fn the_qr_code_renders_as_svg() {
        let svg = crate::api::qr_svg(
            "otpauth://totp/capybara-platform:op?secret=JBSWY3DPEHPK3PXP&issuer=capybara-platform",
        )
        .unwrap();
        assert!(
            svg.starts_with("<?xml") || svg.contains("<svg"),
            "{}",
            &svg[..80.min(svg.len())]
        );
        assert!(svg.contains("</svg>"));
    }
}
