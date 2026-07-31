//! The `/admin/panic` screen: type a phrase, fire the emergency sweep, read
//! exactly what it left exposed.
//!
//! **This is Branch 5's whole reason for existing.** Everything in
//! `crate::admin::panic` (classification) and `crate::admin::confirm` (the
//! typed-phrase state machine) exists to feed this render. Read both modules'
//! docs before this one — this file's job is narrow: put their outputs on
//! screen in the order the spec requires, and nowhere else.
//!
//! **Render order is not negotiable** (spec requirement): `unprotected[]`
//! first and largest, as a blocking alert that never auto-dismisses; then
//! `errors[]`, every entry, as text nodes; then `flattened[]`/`canceled[]` for
//! the record. See [`SweptView`].
//!
//! **This screen displays core-api's error strings verbatim** — the one
//! deliberate exception in this app, scoped and reasoned in
//! `crate::admin`'s module doc. What is NOT relaxed: every string here is a
//! **text node**. No `dangerous_inner_html` anywhere in this file, ever.
//!
//! **No `<form>`, no `r#type: "submit"`.** Same structural rule as
//! `components::order_ticket` (see its doc for why): Dioxus 0.7.9 does not
//! intercept form submits, so the element is removed rather than defended
//! against. The one button on this screen sets its element type explicitly
//! to the non-submitting kind, with an explicit `onclick`.
//!
//! **`disabled:` on the fire button is display, not the guard.** It only
//! takes effect after a re-render, so two clicks in the same animation frame
//! both see it enabled; [`crate::admin::confirm::begin`] is the synchronous,
//! same-frame guard, and it runs as the first statement of the click handler,
//! before any `spawn`.
//!
//! **No `use_server_future` anywhere in this file, or anywhere else in
//! `web-ui`** — every fetch here uses `use_resource`. This screen sits behind
//! `RequireAuth` + `NavHeader`, both of which already stack `use_resource`
//! calls specifically to avoid a Dioxus 0.7.9 fullstack hydration bug that
//! leaves a protected route permanently non-interactive after a fresh load
//! (see `crate::auth::RequireAuth`'s doc). Adding a suspending fetch under
//! that guard reintroduces it.

use dioxus::prelude::*;

use crate::admin::confirm::{self, BeginOutcome, PanicPhase};
use crate::admin::panic::{ErrorItem, PanicOutcome, PanicReport};
use crate::api;
use crate::components::NavHeader;
use crate::csrf::use_csrf_token;

/// The blocking, always-first line: which positions may have no broker-held
/// stop right now, or that the sweep was clean. Named by count and by id, so
/// the headline alone — before any other text on the screen — says exactly
/// what is at risk. This is what [`SweptView`] renders first and largest.
pub(crate) fn unprotected_headline(unprotected: &[String]) -> String {
    if unprotected.is_empty() {
        "Clean sweep: nothing is unprotected. Every position this sweep touched still has \
         its broker-held stop, or was fully closed."
            .to_string()
    } else {
        format!(
            "{} position(s) may be sitting with NO broker-held stop right now: {}.",
            unprotected.len(),
            unprotected.join(", ")
        )
    }
}

/// One `errors[]` entry, rendered as the text this screen shows verbatim
/// (every server string on this screen is a text node — see `crate::admin`'s
/// module doc). An absent `instrument_id` means `scope == "panic_task"`: the
/// sweep's own outcome, not a per-instrument step, is what failed — and that
/// has to be said in words, not left to a blank cell that reads like a typo.
pub(crate) fn error_line(item: &ErrorItem) -> String {
    match &item.instrument_id {
        Some(id) => format!("[{}] {id}: {}", item.scope, item.error),
        None => format!(
            "[{}] no instrument named — the sweep's own outcome is unknown; check the \
             broker directly. {}",
            item.scope, item.error
        ),
    }
}

/// Whether an outcome should read as a disaster on screen. `Swept` is
/// alarming only when it left something unprotected — a clean sweep is good
/// news even though the sweep itself is destructive by design.
/// `AlreadyRunning` is explicitly **not** alarming: it means this click did
/// nothing, not that anything went wrong. `Unreadable`/`Unreachable` are
/// alarming unconditionally — the sweep's effect cannot be proven clean, and
/// "cannot prove clean" must never render as calm.
pub(crate) fn outcome_is_alarming(outcome: &PanicOutcome) -> bool {
    match outcome {
        PanicOutcome::Swept(report) => report.has_unprotected(),
        PanicOutcome::Unreadable | PanicOutcome::Unreachable => true,
        PanicOutcome::AlreadyRunning { .. }
        | PanicOutcome::SessionExpired
        | PanicOutcome::Forbidden
        | PanicOutcome::Unavailable => false,
    }
}

/// The notice for `Unreadable`: never "nothing happened". We cannot prove
/// nothing is unprotected, and claiming a clean sweep here would be the exact
/// lie `crate::admin::panic`'s module doc rules out.
const UNREADABLE_NOTICE: &str = "The server's response could not be understood. This is \
    NEVER read as a clean sweep — the sweep may have cancelled protection it then failed to \
    replace, and there is no way to tell from here. The sweep's effect is UNKNOWN. Check the \
    broker directly.";

/// The notice for `Unreachable`: also never "nothing happened" — the request
/// may have reached core-api and run before the connection failed.
const UNREACHABLE_NOTICE: &str = "The server function could not reach core-api. The sweep \
    may or may not have run, and may have run only partially. The sweep's effect is UNKNOWN. \
    Check the broker directly.";

/// The panic screen. Gated on `admin_available` from `GET /capabilities`,
/// failing **closed**: `None` (still loading, or the fetch failed) and
/// `Some(false)` both render the same "no access" body. This is the opposite
/// posture from `screens::trading::ticket_hidden_reason`, deliberately —
/// there, an unknown state shows the ticket because claiming trading is
/// disarmed when it may not be is its own kind of wrong; here, an unknown
/// state must NOT show admin content, because granting access to a
/// destructive account-wide action while unsure is the dangerous direction,
/// not the cautious one.
#[component]
pub fn AdminPanic() -> Element {
    let caps_res = use_resource(api::capabilities);
    let admin_ok = use_memo(move || {
        caps_res()
            .and_then(|r| r.ok())
            .map(|c| c.admin_available)
            .unwrap_or(false)
    });

    // OWNERSHIP OF `phase`, AND THE ATTEMPT-ID COUNTER IT CARRIES (Task 4;
    // carry-forward (b) from Task 2's review). `confirm::next_attempt_id`
    // derives the next id purely from the CURRENT `PanicPhase` value — there
    // is no persistence layer behind it. This `use_signal` is owned at the
    // top of this route component, which is as high as this screen goes: no
    // wrapping component (`RequireAuth`, `NavHeader`) holds any panic-sweep
    // state above it. That does NOT make the counter durable. Dioxus
    // recreates this signal, resetting the counter to 1, on: a full page
    // reload, and a route away-and-back (the router unmounts/remounts route
    // components on navigation — the same fact `screens::trading::Trading`
    // documents at `action_phase` as a KNOWN RESIDUAL, and this mirrors it).
    // A remount also tears down whatever `spawn`ed future the OLD scope
    // still owned, so a request that was truly in flight at unmount time
    // cannot call `settle` after the remount — but this app has no way to
    // see or cancel a response the browser has already buffered before that
    // teardown finishes. Persisting a live attempt id is its own design
    // question (scope, expiry, cross-tab ownership) and is deliberately NOT
    // implemented here; this comment is the explicit acknowledgment the
    // brief asked for, not a fix.
    let mut phase = use_signal(PanicPhase::default);
    let mut typed = use_signal(String::new);
    let csrf = use_csrf_token();

    if !admin_ok() {
        return rsx! {
            div { class: "min-h-screen bg-slate-50",
                NavHeader {}
                div { class: "mx-auto max-w-3xl p-6",
                    div {
                        role: "alert",
                        class: "rounded-md border border-red-300 bg-red-50 p-4 text-sm text-red-900",
                        "Admin access is required for this screen and could not be confirmed. \
                         Nothing here is armed."
                    }
                }
            }
        };
    }

    let current_phase = phase();
    let in_flight = matches!(current_phase, PanicPhase::InFlight(_));
    let fire_disabled = in_flight || !confirm::phrase_matches(&typed());

    // The click handler. `confirm::begin` is the FIRST statement, before any
    // `.await`/`spawn` — the same-frame double-click guard depends on that
    // ordering (see `confirm::begin`'s doc).
    let fire_csrf = csrf.clone();
    let mut on_fire = move |_: ()| {
        let started = {
            let mut p = phase.write();
            confirm::begin(&mut p, &typed.peek())
        };
        // CARRY-FORWARD (a) from Task 2's review: capture the id `begin`
        // actually returned and move it into the spawned future below.
        // `settle` is called with THIS value, never re-derived from
        // `*phase.read()` at response time — re-reading the phase there is
        // the exact phase-shape-only pattern `confirm::settle`'s attempt-id
        // match exists to replace (see `admin::confirm`'s module doc on the
        // late-response race this closes).
        let id = match started {
            BeginOutcome::Started(id) => id,
            BeginOutcome::PhraseMismatch | BeginOutcome::RefusedInFlight => return,
        };
        let token = fire_csrf.clone();
        spawn(async move {
            let outcome = match api::admin_panic(token).await {
                Ok(o) => o,
                // The server fn refused locally (the same-origin guard) or
                // the call itself failed to complete. Either way the
                // sweep's fate is unknown from here — never "nothing
                // happened".
                Err(_) => PanicOutcome::Unreachable,
            };
            let mut p = phase.write();
            match confirm::settle(&mut p, id, outcome) {
                confirm::SettleOutcome::Settled => {}
                confirm::SettleOutcome::Ignored => {
                    // A late response for a superseded attempt (see
                    // `admin::confirm`'s module doc), or nothing was in
                    // flight at all — dropped without touching the phase,
                    // matching `settle`'s own contract. Not logged:
                    // `crate::admin`'s module doc is explicit that nothing
                    // on this screen is logged, and this branch carries no
                    // wire content anyway.
                }
            }
        });
    };

    rsx! {
        div { class: "min-h-screen bg-slate-50",
            NavHeader {}
            div { class: "mx-auto max-w-3xl p-6",
                h1 { class: "mb-1 text-xl font-bold text-red-800", "Emergency: close everything" }
                p { class: "mb-6 text-sm text-slate-600",
                    "Cancels every resting order and closes every open position, account-wide \
                     (CLAUDE.md #9 — this is not a per-user action). Broker-held stops are \
                     cancelled as part of the sweep, so a position whose close does not succeed \
                     may be left with none."
                }

                if in_flight {
                    div {
                        role: "status",
                        class: "mb-6 rounded-md border border-amber-400 bg-amber-50 p-4 text-sm text-amber-900",
                        p { class: "font-semibold", "Sweep running…" }
                        p {
                            "This can take a while — one open-orders list, N cancels, one \
                             position read, and one place per instrument, all paced through a \
                             single shared rate limiter. A second click, or a reload that tries \
                             again, will be refused with 409 rather than starting a second \
                             sweep."
                        }
                    }
                }

                div { class: "mb-6 rounded-md border border-red-300 bg-white p-4 shadow-sm",
                    label { class: "mb-2 block text-sm font-semibold text-slate-800",
                        "Type "
                        span { class: "font-mono", "{confirm::REQUIRED_PHRASE}" }
                        " exactly to arm the button below."
                        input {
                            r#type: "text",
                            class: "mt-2 block w-full rounded border border-slate-300 px-2 py-1.5 font-mono text-sm",
                            disabled: in_flight,
                            value: "{typed()}",
                            oninput: move |e| typed.set(e.value()),
                        }
                    }
                    button {
                        r#type: "button",
                        disabled: fire_disabled,
                        class: "mt-3 rounded-md bg-red-700 px-4 py-2 text-sm font-bold text-white transition disabled:opacity-50",
                        onclick: move |_| on_fire(()),
                        if in_flight { "Working…" } else { "PANIC — close everything now" }
                    }
                }

                if let PanicPhase::Settled { outcome, .. } = current_phase {
                    // The heading's own emphasis follows `outcome_is_alarming`,
                    // reinforcing (never substituting for) each variant's own
                    // styling in `PanicOutcomeView` below — an operator
                    // scanning past the fire button should see the alarm
                    // register before reading a single word of detail.
                    h2 {
                        class: if outcome_is_alarming(&outcome) {
                            "mb-2 text-sm font-extrabold uppercase tracking-wide text-red-800"
                        } else {
                            "mb-2 text-sm font-semibold uppercase tracking-wide text-slate-500"
                        },
                        "Last sweep result"
                    }
                    PanicOutcomeView { outcome: outcome.clone() }
                }
            }
        }
    }
}

/// One settled attempt's outcome. `AlreadyRunning` renders informational
/// (gray, `role: "status"`), never as a disaster — see `outcome_is_alarming`.
/// `Unreadable`/`Unreachable` render as unmistakable warnings that plainly
/// say the sweep's effect is unknown.
#[component]
fn PanicOutcomeView(outcome: PanicOutcome) -> Element {
    match &outcome {
        PanicOutcome::Swept(report) => rsx! {
            SweptView { report: report.clone() }
        },
        PanicOutcome::AlreadyRunning { message } => rsx! {
            div {
                role: "status",
                class: "rounded-md border border-slate-300 bg-slate-50 p-4 text-sm text-slate-800",
                p { class: "mb-1 font-semibold", "A sweep was already running" }
                p {
                    "This click did nothing — no second sweep was started. Do not retry; check \
                     the broker directly to see what the running sweep has done. The server's \
                     own instruction:"
                }
                p { class: "mt-2 rounded bg-white p-2 font-mono text-xs text-slate-700", "{message}" }
            }
        },
        PanicOutcome::SessionExpired => rsx! {
            div {
                role: "alert",
                class: "rounded-md border border-red-300 bg-red-50 p-4 text-sm text-red-900",
                "Your session expired. Sign in again — nothing was sent."
            }
        },
        PanicOutcome::Forbidden => rsx! {
            div {
                role: "alert",
                class: "rounded-md border border-red-300 bg-red-50 p-4 text-sm text-red-900",
                "Refused (forbidden) — this session may not be an admin, or the CSRF token was \
                 stale. Reload the page for a fresh token. Nothing was sent."
            }
        },
        PanicOutcome::Unavailable => rsx! {
            div {
                role: "alert",
                class: "rounded-md border border-red-300 bg-red-50 p-4 text-sm text-red-900",
                "Trading is disarmed on this deployment — the admin endpoints are not mounted. \
                 Nothing was sent."
            }
        },
        PanicOutcome::Unreadable => rsx! {
            div {
                role: "alert",
                class: "rounded-lg border-4 border-red-700 bg-red-100 p-4 text-sm font-semibold text-red-900",
                "{UNREADABLE_NOTICE}"
            }
        },
        PanicOutcome::Unreachable => rsx! {
            div {
                role: "alert",
                class: "rounded-lg border-4 border-red-700 bg-red-100 p-4 text-sm font-semibold text-red-900",
                "{UNREACHABLE_NOTICE}"
            }
        },
    }
}

/// A [`PanicReport`], rendered in the spec's mandated order:
/// `unprotected[]` first and largest, `errors[]` beneath it (every entry),
/// then `flattened[]`/`canceled[]` for the record.
#[component]
fn SweptView(report: PanicReport) -> Element {
    rsx! {
        // 1. UNPROTECTED — first, largest, and a blocking alert that never
        // auto-dismisses (it stays on screen exactly as long as `phase`
        // holds this `Settled`, which is until another sweep begins — see
        // `confirm::PanicPhase`'s doc).
        if report.has_unprotected() {
            div {
                role: "alert",
                class: "mb-6 rounded-lg border-4 border-red-700 bg-red-100 p-6 text-red-900",
                p { class: "mb-2 text-lg font-extrabold uppercase tracking-wide",
                    "Unprotected positions"
                }
                p { class: "text-base font-semibold", "{unprotected_headline(&report.unprotected)}" }
            }
        } else {
            div {
                role: "status",
                class: "mb-6 rounded-lg border-2 border-emerald-600 bg-emerald-50 p-6 text-emerald-900",
                p { class: "text-lg font-bold", "Clean sweep" }
                p { "{unprotected_headline(&report.unprotected)}" }
            }
        }

        // 2. ERRORS — every entry, as text nodes.
        if !report.errors.is_empty() {
            div { class: "mb-6 rounded-md border border-red-300 bg-white p-4",
                h2 { class: "mb-2 text-sm font-semibold text-red-800", "Errors ({report.errors.len()})" }
                ul { class: "space-y-1",
                    for (i , e) in report.errors.iter().enumerate() {
                        li { key: "{i}", class: "font-mono text-xs text-red-900", "{error_line(e)}" }
                    }
                }
            }
        }

        // 3. FLATTENED / CANCELED — for the record. `flattened[].status` is
        // labeled a submission status, never proof of a fill.
        div { class: "mb-6 rounded-md border border-slate-200 bg-white p-4",
            h2 { class: "mb-2 text-sm font-semibold text-slate-700",
                "Flattened ({report.flattened.len()}) — submission status, not proof of a fill"
            }
            if report.flattened.is_empty() {
                p { class: "text-sm text-slate-400", "None." }
            } else {
                ul { class: "space-y-1",
                    for (i , f) in report.flattened.iter().enumerate() {
                        li { key: "{i}", class: "font-mono text-xs text-slate-800",
                            "{f.instrument_id}: qty {f.qty}, submission status \"{f.status}\""
                            if let Some(id) = &f.broker_order_id {
                                " (broker order {id})"
                            }
                        }
                    }
                }
            }
        }
        div { class: "rounded-md border border-slate-200 bg-white p-4",
            h2 { class: "mb-2 text-sm font-semibold text-slate-700", "Canceled ({report.canceled.len()})" }
            if report.canceled.is_empty() {
                p { class: "text-sm text-slate-400", "None." }
            } else {
                ul { class: "space-y-1",
                    for (i , c) in report.canceled.iter().enumerate() {
                        li { key: "{i}", class: "font-mono text-xs text-slate-800", "{c.broker_order_id}: {c.status}" }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clean_sweep_headline_says_clean_and_names_no_ids() {
        let line = unprotected_headline(&[]);
        assert!(line.to_lowercase().contains("clean"), "{line}");
    }

    #[test]
    fn an_unprotected_headline_names_the_count_and_every_id() {
        let ids = vec!["BTC-USD.X".to_string(), "AAPL.US".to_string()];
        let line = unprotected_headline(&ids);
        assert!(line.contains('2'), "{line}");
        assert!(line.contains("BTC-USD.X"), "{line}");
        assert!(line.contains("AAPL.US"), "{line}");
    }

    #[test]
    fn an_error_line_names_scope_and_instrument_when_present() {
        let item = ErrorItem {
            scope: "flatten".into(),
            instrument_id: Some("SOXL.US".into()),
            error: "place_order: 403 forbidden".into(),
        };
        let line = error_line(&item);
        assert!(line.contains("flatten"), "{line}");
        assert!(line.contains("SOXL.US"), "{line}");
        assert!(line.contains("place_order: 403 forbidden"), "{line}");
    }

    #[test]
    fn a_panic_task_error_line_says_the_sweeps_own_outcome_is_unknown() {
        // An absent instrument_id means scope == "panic_task": the sweep's
        // own outcome, not a per-instrument step, is what failed. The line
        // must say so in words, not leave a blank cell.
        let item = ErrorItem {
            scope: "panic_task".into(),
            instrument_id: None,
            error: "task panicked".into(),
        };
        let line = error_line(&item);
        assert!(line.contains("panic_task"), "{line}");
        assert!(
            line.to_lowercase()
                .contains("sweep's own outcome is unknown"),
            "{line}"
        );
        assert!(line.to_lowercase().contains("check the broker"), "{line}");
    }

    #[test]
    fn a_swept_outcome_is_alarming_only_when_something_is_unprotected() {
        let clean = PanicOutcome::Swept(PanicReport::default());
        assert!(!outcome_is_alarming(&clean));

        let dirty = PanicOutcome::Swept(PanicReport {
            unprotected: vec!["BTC-USD.X".into()],
            ..Default::default()
        });
        assert!(outcome_is_alarming(&dirty));
    }

    #[test]
    fn unreadable_and_unreachable_are_always_alarming() {
        assert!(outcome_is_alarming(&PanicOutcome::Unreadable));
        assert!(outcome_is_alarming(&PanicOutcome::Unreachable));
    }

    #[test]
    fn already_running_is_never_alarming() {
        // It means the click did nothing, not that something went wrong.
        assert!(!outcome_is_alarming(&PanicOutcome::AlreadyRunning {
            message: "a panic sweep has been running for 12s; this request did NOTHING."
                .to_string(),
        }));
    }

    #[test]
    fn session_forbidden_and_unavailable_are_not_alarming() {
        assert!(!outcome_is_alarming(&PanicOutcome::SessionExpired));
        assert!(!outcome_is_alarming(&PanicOutcome::Forbidden));
        assert!(!outcome_is_alarming(&PanicOutcome::Unavailable));
    }

    #[test]
    fn the_unreadable_and_unreachable_notices_never_claim_nothing_happened() {
        for notice in [UNREADABLE_NOTICE, UNREACHABLE_NOTICE] {
            let lower = notice.to_lowercase();
            assert!(lower.contains("unknown"), "{notice}");
            assert!(lower.contains("broker"), "{notice}");
            assert!(
                !lower.contains("nothing happened"),
                "must never read as a no-op: {notice}"
            );
        }
    }
}
