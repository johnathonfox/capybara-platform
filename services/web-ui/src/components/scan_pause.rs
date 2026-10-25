//! **Daily idea scan** switch (DECISIONS 26; operator request 2026-10-24: "an
//! admin toggle to turn off the daily analysis of the scanner/ideas"). Sits on
//! the Ideas screen under the pipeline strip, never on the admin screen, which
//! exists only when submission is armed.
//!
//! Paused, idea-scout runs no scheduled scan and core-api holds scan ideas
//! back from the committee; the operator's own Analyze requests still run.
//! What this shows is core-api's stored setting, which the scout applies on
//! its next tick (the strip above says what the scout last read).
//!
//! **Hiding the buttons is convenience, never the boundary**, as on
//! `ActivationPanel`: core-api's `require_admin` refuses anyone else.
//! Named "Daily idea scan" so it is never taken for the `/scanner` screen,
//! which is a different service.

use contracts::admin_settings::{idea_daily_scan, source, SettingView};
use contracts::idea_ops::ScoutReport;
use dioxus::prelude::*;

use crate::api;
use crate::components::idea_runs::started_et;
use crate::components::ui::{chip_class, Tone, BTN_PRIMARY, BTN_SECONDARY};

/// Whether the screen offers this control: not while the scout's report is
/// still loading (a deployment with the scout off would flash a control it
/// then removes), and not where the report says the scout is off. There env
/// is a full stop, and a setting may only narrow what env arms. An unreadable
/// report still offers it: core-api holds scan ideas whatever the scout says.
pub fn offers_control(scout: Option<&Result<ScoutReport, ServerFnError>>) -> bool {
    match scout {
        None => false,
        Some(Ok(r)) => r.enabled,
        Some(Err(_)) => true,
    }
}

/// Whether core-api's setting reads paused.
pub fn is_paused(v: &SettingView) -> bool {
    v.value == idea_daily_scan::PAUSED
}

/// The state line: "Daily idea scan: On", or "Daily idea scan: Paused by
/// NAME at TIME". A value this build does not know is said as such, never as
/// on.
pub fn setting_line(v: &SettingView) -> String {
    match v.value.as_str() {
        idea_daily_scan::ON => "Daily idea scan: On".to_string(),
        idea_daily_scan::PAUSED => format!("Daily idea scan: Paused{}", by_at(v)),
        other => format!("Daily idea scan: \"{other}\", a value this build does not know"),
    }
}

/// Who turned it back on, and when: shown beside "On" once an admin has set
/// it, so a resume is on the record where the pause was.
pub fn on_fact(v: &SettingView) -> Option<String> {
    (v.value == idea_daily_scan::ON && v.source == source::ADMIN && v.set_by.is_some())
        .then(|| format!("set{}", by_at(v)))
}

/// ` by NAME at TIME`, with whichever of the two core-api sent.
fn by_at(v: &SettingView) -> String {
    let by = v
        .set_by
        .as_deref()
        .map(|b| format!(" by {b}"))
        .unwrap_or_default();
    let at = v
        .set_at
        .as_deref()
        .map(|t| format!(" at {}", started_et(t)))
        .unwrap_or_default();
    format!("{by}{at}")
}

/// The two-step confirm's text: the consequence, never a bare "Are you sure?".
pub fn confirm_text(pausing: bool) -> &'static str {
    if pausing {
        "Pause the daily idea scan? No scan runs and the committee does not grade scan ideas until you resume; Analyze still works."
    } else {
        "Resume the daily idea scan? The next scan runs at its next scheduled time, not straight away, and scan ideas still waiting go to the committee, which spends LLM budget."
    }
}

/// The switch. `setting` is core-api's stored value (`api::idea_scan_setting`);
/// `role` is the session's role, three-state as on the factory's brief form: a
/// role still loading or unreadable is not "not an admin". `on_changed`
/// re-reads the setting, after every attempt whatever its outcome.
#[component]
pub fn ScanPauseControl(
    setting: Option<Result<SettingView, ServerFnError>>,
    role: Option<Result<Option<String>, ()>>,
    on_changed: EventHandler<()>,
) -> Element {
    let csrf = crate::csrf::use_csrf_state();
    let mut busy = use_signal(|| false);
    let mut notice = use_signal(|| Option::<String>::None);
    // The pending confirmation, if any: true to pause, false to resume.
    let mut pending = use_signal(|| Option::<bool>::None);

    let admin = matches!(&role, Some(Ok(r)) if crate::screens::strategy_detail::may_change_activation(r.as_deref()));
    // What the button does (true pauses), offered only on a value this build
    // knows: an unknown one is neither on nor paused, so neither is right.
    let offer = match &setting {
        Some(Ok(v)) if v.value == idea_daily_scan::ON => Some(true),
        Some(Ok(v)) if v.value == idea_daily_scan::PAUSED => Some(false),
        _ => None,
    };
    let offer_class = if offer == Some(true) {
        BTN_SECONDARY
    } else {
        BTN_PRIMARY
    };

    // Captured as an owned value BEFORE the closure, as on `ActivationPanel`.
    let run_token = csrf.token().map(str::to_string);
    let mut run = move |pause: bool| {
        let token = run_token.clone();
        busy.set(true);
        notice.set(None);
        pending.set(None);
        spawn(async move {
            match api::set_idea_scan(pause, token).await {
                Ok(api::ActivationOutcome::Ok) => notice.set(None),
                Ok(api::ActivationOutcome::Refused { status, message }) => {
                    notice.set(Some(format!("Refused ({status}): {message}")))
                }
                Ok(api::ActivationOutcome::Unreachable) => notice.set(Some(
                    "Could not reach the server. The change MAY have taken effect — \
                     the state above is re-read; check it before trying again."
                        .to_string(),
                )),
                Err(e) => notice.set(Some(format!("Failed: {e}"))),
            }
            // Re-read in every branch, including the failures. core-api's
            // setting is the authority; what this screen believed is not.
            on_changed.call(());
            busy.set(false);
        });
    };

    rsx! {
        section { class: "mb-4 rounded-xl border border-slate-200 bg-white p-3 text-sm",
            "aria-label": "Daily idea scan",
            div { class: "flex flex-wrap items-center gap-2",
                match &setting {
                    None => rsx! {
                        span { class: "text-xs text-slate-500", "Daily idea scan · reading…" }
                    },
                    Some(Err(_)) => rsx! {
                        span { class: "font-medium text-slate-700", "Daily idea scan" }
                        span { class: chip_class(Tone::Warn), "UNKNOWN" }
                        span { class: "text-xs text-slate-600",
                            "core-api could not be asked; this is not the same as on or paused."
                        }
                    },
                    Some(Ok(v)) => rsx! {
                        span {
                            class: if is_paused(v) { "font-medium text-amber-900" } else { "font-medium text-slate-700" },
                            "{setting_line(v)}"
                        }
                        if let Some(f) = on_fact(v) {
                            span { class: "text-xs text-slate-500", "{f}" }
                        }
                    },
                }
                if admin {
                    if let Some(pausing) = offer {
                        button {
                            r#type: "button",
                            disabled: busy() || csrf.is_pending(),
                            class: offer_class,
                            onclick: move |_| pending.set(Some(pausing)),
                            if pausing { "Pause daily scan" } else { "Resume daily scan" }
                        }
                    }
                }
            }
            if !admin {
                p { class: "mt-1 text-xs text-slate-500",
                    match role {
                        None => "Checking your role…",
                        Some(Err(())) => "Could not read your role; refresh to try again.",
                        Some(Ok(_)) => "Pausing the daily idea scan is admin-only.",
                    }
                }
            }
            // Two-step, as on activation: the consequence is stated in the
            // prompt rather than left to a generic "Are you sure?".
            if let Some(pausing) = pending() {
                div { class: "mt-3 rounded border border-amber-300 bg-amber-50 p-3", role: "alertdialog",
                    p { class: "text-sm text-amber-900", "{confirm_text(pausing)}" }
                    div { class: "mt-2 flex gap-2",
                        button {
                            r#type: "button",
                            class: "rounded bg-amber-700 px-3 py-1 text-sm font-medium text-white hover:bg-amber-800",
                            onclick: move |_| run(pausing),
                            if pausing { "Yes, pause" } else { "Yes, resume" }
                        }
                        button {
                            r#type: "button",
                            class: "rounded border border-slate-300 px-3 py-1 text-sm text-slate-700",
                            onclick: move |_| pending.set(None),
                            "Cancel"
                        }
                    }
                }
            }
            if let Some(n) = notice() {
                p { class: "mt-2 text-sm text-red-800", role: "alert", "{n}" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::render;
    use contracts::admin_settings::IDEA_DAILY_SCAN;
    use contracts::idea_ops::kind;

    fn view(value: &str, by: Option<&str>, at: Option<&str>) -> SettingView {
        SettingView {
            key: IDEA_DAILY_SCAN.into(),
            value: value.into(),
            default: idea_daily_scan::ON.into(),
            source: if by.is_some() {
                source::ADMIN.into()
            } else {
                source::DEFAULT.into()
            },
            set_by: by.map(str::to_string),
            set_at: at.map(str::to_string),
            changed: None,
        }
    }

    // 2026-10-24 13:05:00Z = 09:05 ET (EDT); core-api writes `to_rfc3339()`.
    const AT: &str = "2026-10-24T13:05:00.123456+00:00";

    #[test]
    fn the_line_says_on_or_paused_by_whom_and_when() {
        assert_eq!(
            setting_line(&view(idea_daily_scan::ON, None, None)),
            "Daily idea scan: On"
        );
        assert_eq!(
            setting_line(&view(idea_daily_scan::PAUSED, Some("jfox"), Some(AT))),
            "Daily idea scan: Paused by jfox at Oct 24 09:05:00 ET"
        );
        // Whatever core-api sent, never a guessed name or time.
        assert_eq!(
            setting_line(&view(idea_daily_scan::PAUSED, None, None)),
            "Daily idea scan: Paused"
        );
        let unknown = setting_line(&view("off", Some("jfox"), Some(AT)));
        assert!(
            unknown.contains("a value this build does not know"),
            "{unknown}"
        );
        assert!(!unknown.contains("On"), "{unknown}");
        // A resume is on the record; the default is not anyone's.
        assert_eq!(
            on_fact(&view(idea_daily_scan::ON, Some("jfox"), Some(AT))).as_deref(),
            Some("set by jfox at Oct 24 09:05:00 ET")
        );
        assert_eq!(on_fact(&view(idea_daily_scan::ON, None, None)), None);
        assert_eq!(
            on_fact(&view(idea_daily_scan::PAUSED, Some("jfox"), Some(AT))),
            None
        );
    }

    #[test]
    fn the_confirm_states_the_consequence() {
        assert_eq!(
            confirm_text(true),
            "Pause the daily idea scan? No scan runs and the committee does not grade scan ideas until you resume; Analyze still works."
        );
        let resume = confirm_text(false);
        assert!(resume.contains("not straight away"), "{resume}");
        assert!(resume.contains("LLM budget"), "{resume}");
    }

    fn scout_report(enabled: bool) -> ScoutReport {
        serde_json::from_value(serde_json::json!({
            "kind": kind::IDEA_SCOUT, "generated_at_ns": 1, "started_at_ns": 1,
            "enabled": enabled, "state": if enabled { "running" } else { "disabled" }
        }))
        .unwrap()
    }

    #[test]
    fn the_control_is_offered_only_where_the_scout_is_armed() {
        assert!(offers_control(Some(&Ok(scout_report(true)))));
        // Env off is a full stop: no control, the strip's flag line stays.
        assert!(!offers_control(Some(&Ok(scout_report(false)))));
        // Still reading: no control that a disabled deployment would remove.
        assert!(!offers_control(None));
        // Unreadable: core-api still holds scan ideas, so the switch stays.
        assert!(offers_control(Some(&Err(ServerFnError::new("x")))));
    }

    #[derive(Props, Clone, PartialEq)]
    struct Host {
        setting: Option<Result<SettingView, ServerFnError>>,
        role: Option<Result<Option<String>, ()>>,
    }

    /// `ScanPauseControl` reads the CSRF state from context, which
    /// `RequireAuth` provides in the app; this host provides one that never
    /// settles in a test.
    fn host(p: Host) -> Element {
        let csrf: crate::csrf::CsrfResource =
            use_resource(|| async { Err::<String, ServerFnError>(ServerFnError::new("none")) });
        use_context_provider(|| csrf);
        rsx! { ScanPauseControl { setting: p.setting, role: p.role, on_changed: move |_| {} } }
    }

    fn admin() -> Option<Result<Option<String>, ()>> {
        Some(Ok(Some("admin".to_string())))
    }

    #[test]
    fn an_admin_gets_pause_while_on_and_resume_while_paused() {
        let on = render(
            host,
            Host {
                setting: Some(Ok(view(idea_daily_scan::ON, None, None))),
                role: admin(),
            },
        );
        assert!(on.contains("Daily idea scan: On"), "{on}");
        assert!(
            on.contains("Pause daily scan") && !on.contains("Resume daily scan"),
            "{on}"
        );
        assert!(!on.contains("admin-only"), "{on}");
        // The confirm is a second step, not shown until asked for.
        assert!(!on.contains("alertdialog"), "{on}");

        let paused = render(
            host,
            Host {
                setting: Some(Ok(view(idea_daily_scan::PAUSED, Some("jfox"), Some(AT)))),
                role: admin(),
            },
        );
        assert!(
            paused.contains("Daily idea scan: Paused by jfox at Oct 24 09:05:00 ET"),
            "{paused}"
        );
        assert!(
            paused.contains("Resume daily scan") && !paused.contains("Pause daily scan"),
            "{paused}"
        );
    }

    #[test]
    fn anyone_else_sees_the_state_read_only() {
        let paused = Some(Ok(view(idea_daily_scan::PAUSED, Some("jfox"), Some(AT))));
        for (role, says) in [
            (Some(Ok(Some("trader".to_string()))), "admin-only"),
            (Some(Ok(None)), "admin-only"),
            (None, "Checking your role"),
            (Some(Err(())), "Could not read your role"),
        ] {
            let html = render(
                host,
                Host {
                    setting: paused.clone(),
                    role,
                },
            );
            assert!(html.contains("Paused by jfox"), "{html}");
            assert!(html.contains(says), "{says}: {html}");
            assert!(
                !html.contains("Resume daily scan") && !html.contains("Pause daily scan"),
                "{html}"
            );
        }
    }

    #[test]
    fn an_unread_or_unknown_setting_offers_no_button_and_is_never_on() {
        let failed = render(
            host,
            Host {
                setting: Some(Err(ServerFnError::new("x"))),
                role: admin(),
            },
        );
        assert!(failed.contains("UNKNOWN"), "{failed}");
        assert!(!failed.contains(": On"), "{failed}");
        assert!(!failed.contains("Pause daily scan"), "{failed}");

        let loading = render(
            host,
            Host {
                setting: None,
                role: admin(),
            },
        );
        assert!(loading.contains("reading…"), "{loading}");
        assert!(!loading.contains("Pause daily scan"), "{loading}");

        let odd = render(
            host,
            Host {
                setting: Some(Ok(view("off", Some("jfox"), Some(AT)))),
                role: admin(),
            },
        );
        assert!(odd.contains("does not know"), "{odd}");
        assert!(
            !odd.contains("Pause daily scan") && !odd.contains("Resume daily scan"),
            "{odd}"
        );
    }
}
