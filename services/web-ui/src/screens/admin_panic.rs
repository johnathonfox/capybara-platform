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
use crate::components::capabilities::use_capabilities;
use crate::csrf::use_csrf_token;

/// Which of three states the top-of-screen banner is in, ordered most to
/// least alarming. **`Unclear` is the state Critical 1 (Task 4 review) was
/// filed against:** `unprotected` empty is NOT by itself "clean" — core-api
/// returns exactly `unprotected: []` with a non-empty `errors` from
/// `enumeration_failure` (`core-api/src/admin/panic.rs:180`, sweep never
/// started — ledger unreadable) and from `task_lost`
/// (`core-api/src/admin/panic.rs:207`, the sweep's own outcome is unknown),
/// specifically *because* neither function can prove anything is safe, not
/// because everything is. The same shape can also arise from an ordinary
/// `"cancel"`-scope failure: a resting order that failed to cancel is still
/// live and can reopen a position, and that failure never gets reflected
/// into `unprotected` at all. `enumeration_failure`'s own doc says it
/// plainly: *"An empty `PanicReport` would serialize as a clean success and
/// tell the operator every position is fine, which is the one thing we do
/// not know."* This screen is the "elsewhere" that doc is counting on to say
/// so — collapsing `Unclear` into `Clean` here is exactly the lie
/// `crate::admin::panic`'s module doc rules out at the classification layer,
/// reintroduced at the render layer. This type is what makes that
/// impossible by construction: there is no code path that can reach a
/// "clean" render while `errors` is non-empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SweepBannerState {
    /// `unprotected` names at least one instrument.
    Unprotected,
    /// `unprotected` is empty AND `errors` is non-empty: the sweep did not
    /// complete cleanly and nothing here can be read as "safe".
    Unclear,
    /// `unprotected` and `errors` are both empty.
    Clean,
}

/// Whether this screen may render its armed body — **three states, because
/// two was a bug** (B5-BL2).
///
/// The gate collapsed "still loading" into "denied", so every legitimate admin
/// saw a confident red *"Admin access is required … Nothing here is armed"*
/// alert on first paint, until `GET /capabilities` resolved a moment later.
/// That is the `B4-BL6` shape at the capabilities seam: *we could not ask yet*
/// rendered identically to *we asked and the answer was no*.
///
/// **The fail-closed posture is not relaxed and must not be.** Granting access
/// to a destructive account-wide action while unsure is the dangerous
/// direction, so anything that is not a positive `true` still refuses — the fix
/// is a distinct *loading* state, not a different default. [`AdminGate::Denied`]
/// still covers a fetch that failed outright.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AdminGate {
    /// `GET /capabilities` has not answered yet. Renders neutral copy and no
    /// admin content.
    Checking,
    /// It answered `false`, or it failed. Renders the refusal.
    Denied,
    /// It answered `true`.
    Allowed,
}

/// The pure decision behind [`AdminGate`]. The outer `Option` is "has the
/// resource resolved"; the inner one is "did it succeed" — collapsing either
/// into a bare `bool` is what produced B5-BL2.
pub(crate) fn admin_gate(available: Option<Option<bool>>) -> AdminGate {
    match available {
        None => AdminGate::Checking,
        Some(Some(true)) => AdminGate::Allowed,
        // Answered `false`, or the fetch errored. Both refuse.
        Some(_) => AdminGate::Denied,
    }
}

/// [`admin_gate`], except that once access has been confirmed (`confirmed`),
/// a refetch that errors keeps it; an explicit `false` still refuses.
pub(crate) fn admin_gate_latched(available: Option<Option<bool>>, confirmed: bool) -> AdminGate {
    match available {
        Some(None) if confirmed => AdminGate::Allowed,
        other => admin_gate(other),
    }
}

/// The pure decision [`SweepBannerState`] is computed from. `unprotected`
/// takes priority — a report can carry both a named unprotected instrument
/// and unrelated errors, and the named list is the more specific, more
/// actionable fact.
pub(crate) fn sweep_banner_state(report: &PanicReport) -> SweepBannerState {
    if !report.unprotected.is_empty() {
        SweepBannerState::Unprotected
    } else if !report.unconfirmed.is_empty() || !report.errors.is_empty() {
        // B5-BL9. `unconfirmed` is named EXPLICITLY rather than left to the
        // `errors` clause. Today every unconfirmed id also carries a `flatten`
        // error, so `errors` alone would happen to catch it -- but that is a
        // coincidence of how core-api populates the two, and the day someone
        // stops emitting the paired error, a report saying "we could not check
        // whether these are exposed" would render as Clean. `confirmed_flat` is
        // deliberately NOT here: a successful broker read positively saying the
        // position is not there is the one case this ticket exists to stop
        // treating as an alarm.
        SweepBannerState::Unclear
    } else {
        SweepBannerState::Clean
    }
}

/// The blocking, always-first line under the banner heading. Named by count
/// and by id in the `Unprotected` case; in `Unclear` it deliberately names NO
/// specific position (we do not know which, if any, are at risk — inventing
/// specificity here would be its own kind of lie) and instead says plainly
/// that this is not a confirmed clean sweep. This is what [`SweptView`]
/// renders first and largest.
///
/// **`Clean`'s wording rests on a core-api contract this crate cannot check,
/// and that is why it is narrower than it used to be** (B5-BL7). The old text
/// said every touched position "was fully closed", which is a claim about
/// *fills*. `unprotected: []` only means that — rather than "every close was
/// submitted" — because `panic_all` takes a **second** broker-truth read after
/// the mop-up and folds it through `apply_naked_positions`
/// (`core-api/src/admin/panic.rs`). Nothing in web-ui states or tests that
/// dependency, so deleting that second read upstream would silently turn this
/// line into a false safety claim with every test here still green.
///
/// Two further wrinkles made the old wording wrong even *with* the second read:
/// the guarantee holds only **beyond dust** (a residual inside
/// `naked_residual_shortfall`'s tolerance is never named in `unprotected`, and
/// its stops were cancelled), and the line sat directly above a section saying
/// the opposite about the same sweep ("submission status, not proof of a
/// fill"). So `Clean` now says exactly what the report can support — no broker
/// position beyond dust left without a stop — and points at the blotter for the
/// fill question rather than answering it.
pub(crate) fn unprotected_headline(report: &PanicReport) -> String {
    match sweep_banner_state(report) {
        SweepBannerState::Unprotected => format!(
            "{} position(s) may be sitting with NO broker-held stop right now: {}.",
            report.unprotected.len(),
            report.unprotected.join(", ")
        ),
        SweepBannerState::Unclear => "The sweep did NOT complete cleanly, and no position can \
             be confirmed unprotected OR safe from this report alone. This is NOT a clean \
             sweep — check the broker directly. See the errors below for what failed."
            .to_string(),
        SweepBannerState::Clean => "Clean sweep: no open broker position beyond dust was left \
             without a stop. Small residual quantities are not reported here and their stops \
             were cancelled, and this does not by itself confirm any individual close filled — \
             check the orders below."
            .to_string(),
    }
}

/// One `errors[]` entry, rendered as the text this screen shows verbatim
/// (every server string on this screen is a text node — see `crate::admin`'s
/// module doc). An absent `instrument_id` means this failure is not about one
/// instrument's step — `scope == "panic_task"` (the sweep's own outcome is
/// unknown) is the most common case but not the only one: core-api's
/// `enumeration_failure` also reports `instrument_id: None` under scope
/// `"flatten"` when the sweep never started at all (see [`ErrorItem`]'s own
/// doc). Either way this has to be said in words, not left to a blank cell
/// that reads like a typo.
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
/// alarming whenever [`sweep_banner_state`] is not [`SweepBannerState::Clean`]
/// — that covers both a named `unprotected` list AND the `Unclear` state
/// (Critical 1, Task 4 review): a report whose sweep did not complete
/// cleanly must never read as calm just because nothing happens to be named
/// in `unprotected`. `AlreadyRunning` is explicitly **not** alarming: it
/// means this click did nothing, not that anything went wrong.
/// `Unreadable`/`Unreachable` are alarming unconditionally — the sweep's
/// effect cannot be proven clean, and "cannot prove clean" must never render
/// as calm.
pub(crate) fn outcome_is_alarming(outcome: &PanicOutcome) -> bool {
    match outcome {
        PanicOutcome::Swept(report) => {
            !matches!(sweep_banner_state(report), SweepBannerState::Clean)
        }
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
    let caps_res = use_capabilities();
    // Capabilities are refetched every 60s. A refetch ERROR must not take
    // back access already confirmed: that unmounts the screen mid-sweep and
    // drops the narrow sweeps' reports. Only an explicit `false` does, and
    // core-api checks the role on every sweep regardless.
    let mut admin_confirmed = use_signal(|| false);
    use_effect(move || {
        if let Some(Ok(c)) = caps_res() {
            admin_confirmed.set(c.admin_available);
        }
    });
    let gate = use_memo(move || {
        admin_gate_latched(
            caps_res().map(|r| r.ok().map(|c| c.admin_available)),
            admin_confirmed(),
        )
    });

    // OWNERSHIP OF `phase`, AND WHAT LOSING IT COSTS (Task 4; carry-forward
    // (b) from Task 2's review; corrected per the Task 4 review, Important
    // 3). This `use_signal` is owned at the top of this route component.
    //
    // **A stale response colliding with a freshly-minted id=1 is NOT a real
    // risk — it is structurally impossible, not merely rare.** An earlier
    // version of this comment worried about it. `phase` is a per-scope
    // `Signal`, and the future `spawn`ed in `on_fire` below captures THAT
    // specific signal instance by value. A remount (reload, or navigating
    // away from `/admin/panic` and back) tears down this scope and creates a
    // brand-new one with its own new `Signal` — Dioxus drops every task the
    // old scope owned when the scope is torn down, so a surviving task
    // cannot call `settle` on the new instance at all, let alone collide
    // with it. There is no code path from an old attempt into a new scope's
    // counter.
    //
    // **What actually happens, and is real: reload or navigate-away
    // mid-sweep (or right after one finishes) destroys the visible report.**
    // The remounted screen starts at plain `Idle`, with nothing on screen to
    // say a sweep ever ran — and this app has no OTHER surface that shows
    // `unprotected` for this sweep until Sweep history (gap #82) re-reads
    // core-api's `admin_actions` row below. That is the exact
    // "reads as nothing happened" failure this screen's brief bans for
    // `Unreadable`/`Unreachable`, reached through a different door: not a
    // bad response, but F5.
    //
    // **Partial mitigation, currently unsignposted.** If the sweep is
    // genuinely still running server-side when the operator retypes the
    // phrase and fires again, `panic_guard` answers 409 and this screen
    // renders `AlreadyRunning` with the server's own message — so a reload
    // *during* a sweep does not silently start a second one. But if the
    // sweep already finished server-side before the reload, a re-fire is
    // simply a brand-new sweep. Sweep history (gap #82) now lists it, and
    // the Idle note points there before firing again.
    //
    // **Correction to an earlier claim in this comment: this is not "as
    // high as this screen goes."** `RequireAuth` (`crate::auth`) is the
    // layout wrapping every protected route and persists across navigation
    // between them — it is not remounted by a route away-and-back the way
    // `AdminPanic` itself is. A `provide_context` placed in `RequireAuth`
    // would therefore survive navigating away from `/admin/panic` and back;
    // only a full page reload would still reset it. That is NOT implemented
    // here — persisting a live attempt id/report is its own design question
    // (scope, expiry, cross-tab ownership, and now also "how long is a
    // stale report still trustworthy to show") — this paragraph exists so
    // the next person doesn't have to rediscover that a better home for this
    // state exists before deciding whether it's worth using.
    let mut phase = use_signal(PanicPhase::default);
    let mut typed = use_signal(String::new);
    let csrf = use_csrf_token();
    let user_res = use_resource(api::current_user);

    // The session a persisted report is scoped to. Two levels of `Option`:
    // the outer is "has `GET /auth/me` answered", the inner "is anyone signed
    // in" — the same rule `screens::trading` follows, and for the same reason
    // (a save tagged before the user resolves is a save no later reload can
    // read back).
    let username_now = move || user_res().map(|r| r.ok().flatten().map(|u| u.username));

    // B5-BL1. A reload used to leave nothing on screen to say a sweep ever
    // ran, on the one screen with no other surface for `unprotected`. Restored
    // AFTER hydration, never in a `use_signal` initializer.
    let mut restored = use_signal(|| Option::<crate::admin::persist::PersistedSweep>::None);
    // Gap #82: bumped when any sweep settles, so Sweep history re-reads the
    // audit row core-api wrote before it answered.
    let mut history_gen = use_signal(|| 0u32);
    use_effect(move || {
        let Some(username) = username_now() else {
            return; // session not known yet
        };
        // Never clobber a sweep fired in THIS page instance — that one is
        // strictly more current than anything storage holds.
        if matches!(*phase.peek(), PanicPhase::Idle) {
            restored.set(crate::admin::persist::load(username.as_deref()));
        }
    });

    match gate() {
        AdminGate::Allowed => {}
        // B5-BL2. Still asking. Neutral, NOT the red refusal — for a
        // legitimate admin that alert was briefly and confidently wrong on
        // every single load. Nothing admin is rendered here either, so the
        // fail-closed posture is untouched: this is a third state, not a
        // softened default.
        AdminGate::Checking => {
            return rsx! {
                div { class: "min-w-0",
                    div { class: "mx-auto max-w-6xl p-6",
                        div {
                            role: "status",
                            class: "rounded-md border border-slate-300 bg-white p-4 text-sm text-slate-600",
                            "Checking admin access…"
                        }
                    }
                }
            };
        }
        AdminGate::Denied => {
            return rsx! {
                div { class: "min-w-0",
                    div { class: "mx-auto max-w-6xl p-6",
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
            let outcome_for_persist = outcome.clone();
            let mut p = phase.write();
            match confirm::settle(&mut p, id, outcome) {
                confirm::SettleOutcome::Settled => {
                    // B5-BL1: persist BEFORE anything else, so a reload a
                    // moment from now still finds the report. Includes
                    // `Unreadable`/`Unreachable` — the variants whose whole
                    // point is that the sweep's effect is unknown.
                    if let Some(username) = username_now() {
                        crate::admin::persist::save(&outcome_for_persist, username.as_deref());
                    }
                    // A fresh sweep supersedes any restored one on screen.
                    restored.set(None);
                    // IMPORTANT 2 (Task 4 review): without this, the phrase
                    // an operator typed to fire sweep #1 is STILL in the
                    // input after it settles. `in_flight` alone flips back
                    // to false, `phrase_matches` is still true, and the big
                    // red button re-arms with NO further operator act —
                    // one click re-runs the entire sweep, re-cancelling
                    // protective orders on positions the operator may have
                    // just re-protected by hand. `confirm::begin`'s own doc
                    // is explicit that "a second sweep must cost the same
                    // deliberate act as the first"; clearing here, on every
                    // genuine settle regardless of outcome (including
                    // `AlreadyRunning`/`Unreadable`/etc.), is what actually
                    // enforces that on this screen — `begin` alone cannot,
                    // since it only ever sees whatever is in `typed` at
                    // click time.
                    typed.set(String::new());
                    history_gen.with_mut(|g| *g += 1);
                }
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
        div { class: "min-w-0",
            div { class: "mx-auto max-w-6xl p-6",
                h1 { class: "mb-1 text-2xl font-bold tracking-tight text-red-800", "Close everything" }
                p { class: "mb-6 max-w-3xl text-[15px] leading-relaxed text-slate-600",
                    "Cancels every resting order and closes every open position on the account, \
                     including bot positions. Broker-held stops are cancelled as part of the \
                     sweep, so a position whose close fails may be left with none."
                }

                if in_flight {
                    div {
                        role: "status",
                        class: "mb-6 rounded-xl border border-amber-400 bg-amber-50 p-4 text-sm text-amber-900",
                        p { class: "font-semibold", "Sweep running. Stay on this page." }
                        p { class: "mt-1",
                            "Its report is only shown here. Leaving or reloading does not stop the \
                             sweep, but you would lose the report. Do not fire again to check on it."
                        }
                        // The mechanics, for whoever is debugging. Nothing removed,
                        // only folded away (UI review: operator copy first).
                        details { class: "mt-2 text-xs",
                            summary { class: "cursor-pointer", "What is happening" }
                            p { class: "mt-1",
                                "One open-orders list, N cancels, one position read, and one place per \
                                 instrument, all paced through a single shared rate limiter. While it \
                                 runs, a second click or a reload that tries again is refused with 409 \
                                 rather than starting a second sweep. Once it has finished, firing \
                                 again starts a real new sweep."
                            }
                        }
                    }
                }

                // B5-BL4: ABOVE the fire card, not below it. The report is the
                // one thing this screen exists to show, and it used to sit
                // roughly 480 px down — under the heading, the warning
                // paragraph and the phrase/fire card — so on a short viewport
                // the operator had to scroll to reach it immediately after the
                // most stressful click in the application.
                // B5-BL1: a sweep restored from this tab's storage, shown ONLY
                // when this page instance has not itself fired one. Under an
                // explicit banner — never as though it were the result of
                // something the operator just did (see `admin::persist`).
                if let Some(entry) = restored() {
                    div { class: "mb-6",
                        p {
                            class: "mb-2 rounded-md bg-amber-50 p-3 text-xs font-semibold text-amber-900",
                            role: "status",
                            "{crate::admin::persist::age_note(entry.at_ms, crate::admin::persist::now_ms())}"
                        }
                        h2 { class: "mb-2 text-sm font-semibold uppercase tracking-wide text-slate-500",
                            "Earlier sweep result"
                        }
                        PanicOutcomeView { outcome: entry.outcome.clone() }
                    }
                }

                if let PanicPhase::Settled { outcome, .. } = &current_phase {
                    // The heading's own emphasis follows `outcome_is_alarming`,
                    // reinforcing (never substituting for) each variant's own
                    // styling in `PanicOutcomeView` — an operator scanning the
                    // screen should see the alarm register before reading a
                    // single word of detail.
                    h2 {
                        class: if outcome_is_alarming(outcome) {
                            "mb-2 text-sm font-extrabold uppercase tracking-wide text-red-800"
                        } else {
                            "mb-2 text-sm font-semibold uppercase tracking-wide text-slate-500"
                        },
                        "Last sweep result"
                    }
                    div { class: "mb-6", PanicOutcomeView { outcome: outcome.clone() } }
                }

                div { class: "mb-6 rounded-xl border border-red-300 bg-white p-4",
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
                        class: "mt-3 {crate::components::ui::BTN_DANGER}",
                        onclick: move |_| on_fire(()),
                        if in_flight { "Working…" } else { "Close everything now" }
                    }
                }

                h2 { class: "mb-2 text-base font-semibold text-slate-900", "Narrower sweeps" }
                div { class: "mb-6 grid gap-4 md:grid-cols-2",
                    NarrowSweepCard {
                        sweep: api::NarrowSweep::CancelAllOrders,
                        title: "Cancel all orders",
                        body: "Cancels every resting order on the account and closes nothing. This \
                               also removes every protective stop: positions stay open with no \
                               broker-held exit. For one runaway bot, deactivating it or cancelling \
                               its orders on its strategy page is narrower.",
                        disabled: in_flight,
                        on_settled: move |_| history_gen.with_mut(|g| *g += 1),
                    }
                    NarrowSweepCard {
                        sweep: api::NarrowSweep::FlattenAllPositions,
                        title: "Close all positions",
                        // core-api sizes each close by the broker's
                        // qty_available, which a resting stop or bracket
                        // reserves in full (`submit/close.rs`): those come
                        // back "nothing closeable" and stay open.
                        body: "Closes open positions at market and cancels nothing. A position \
                               whose stop or bracket is resting at the broker cannot be closed \
                               this way: the broker holds its quantity for the stop, so it is \
                               refused and stays open. To close protected positions, use Close \
                               everything above, which cancels first.",
                        disabled: in_flight,
                        on_settled: move |_| history_gen.with_mut(|g| *g += 1),
                    }
                }

                SweepHistory { refresh: history_gen() }

                // B5-BL1a. Said on the Idle screen only — once a report is on
                // screen the operator can see for themselves that there is one,
                // and repeating this under it would just add noise to the
                // surface that is supposed to be read first.
                if matches!(current_phase, PanicPhase::Idle) {
                    p { class: "text-xs text-slate-500",
                        "This page shows the last sweep fired from this browser tab and keeps it \
                         across a reload. A sweep fired elsewhere (another tab, device, or the MCP \
                         tools) is in Sweep history below: check it before firing another. \
                         Re-firing is a real new sweep, not a way to re-read an old one."
                    }
                }
            }
        }
    }
}

/// The phrase each narrower sweep asks for. Like Panic's, deliberately not
/// something typed by reflex: both sweeps act on the whole account.
pub(crate) fn narrow_phrase(sweep: api::NarrowSweep) -> &'static str {
    match sweep {
        api::NarrowSweep::CancelAllOrders => "CANCEL ALL ORDERS",
        api::NarrowSweep::FlattenAllPositions => "CLOSE ALL POSITIONS",
    }
}

/// How loud a narrow sweep's banner is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NarrowTone {
    /// Something the operator must act on: stops gone, or the outcome is
    /// not known.
    Alarm,
    /// Nothing was there to act on.
    Quiet,
}

/// The banner for a narrower sweep's report: `(tone, title, text)`. Never
/// [`sweep_banner_state`]'s "Clean sweep": that wording rests on panic_all's
/// second broker-truth read, which neither narrow endpoint takes, and
/// core-api always sends their `unprotected` as `[]`
/// (`core-api/src/admin/http.rs`). Cancel-all removes every protective stop
/// by design, and a flatten's closes are submissions, not fills.
///
/// It states only what the report proves. A lost sweep task (`*_task`
/// scope) or a report with errors and nothing done is "not confirmed", not
/// "stops removed" or "still open": a failed `DELETE /v2/orders` cancels
/// nothing, and a lost flatten task may have sent closes.
pub(crate) fn narrow_headline(
    sweep: api::NarrowSweep,
    report: &PanicReport,
) -> (NarrowTone, &'static str, String) {
    let failed = report.errors.len();
    if report.errors.iter().any(|e| e.scope.ends_with("_task")) {
        return (
            NarrowTone::Alarm,
            "Outcome unknown",
            "The sweep did not report back, so nothing here is confirmed: orders may or may not \
             have been cancelled, and positions may or may not have been closed. Check Orders \
             and Positions at the broker before firing anything again."
                .to_string(),
        );
    }
    match sweep {
        api::NarrowSweep::CancelAllOrders => {
            let done = report.canceled.len();
            if done == 0 && failed == 0 {
                return (
                    NarrowTone::Quiet,
                    "Nothing to cancel",
                    "The broker held no resting orders. Nothing was cancelled and no stop was \
                     removed."
                        .to_string(),
                );
            }
            if done == 0 {
                return (
                    NarrowTone::Alarm,
                    "Not completed",
                    format!(
                        "No cancel was confirmed and {failed} error(s) came back. Orders, \
                         including stops, may still be resting. Check Orders before firing again."
                    ),
                );
            }
            let mut text = format!(
                "{done} order(s) cancelled and nothing closed. Every protective stop among them \
                 went too: open positions have no broker-held exit until they are protected \
                 again. Check Positions."
            );
            if failed > 0 {
                text.push_str(&format!(
                    " {failed} error(s) came back: some orders may still be resting."
                ));
            }
            (NarrowTone::Alarm, "Stops removed", text)
        }
        api::NarrowSweep::FlattenAllPositions => {
            let sent = report.flattened.len();
            if sent == 0 && failed == 0 {
                return (
                    NarrowTone::Quiet,
                    "Nothing to close",
                    "No open position was found. Nothing was sent.".to_string(),
                );
            }
            let mut text = format!(
                "{sent} close(s) sent at market. A submission is not a fill. Resting orders, \
                 including stops, were not touched. Check Positions and Orders."
            );
            if failed > 0 {
                text.push_str(&format!(
                    " {failed} close(s) were refused or failed: those positions are probably \
                     still open (one whose stop holds its quantity is refused)."
                ));
            }
            (NarrowTone::Alarm, "Closes submitted, not confirmed", text)
        }
    }
}

/// One of the narrower sweeps (gap #6): arm, type the sweep's phrase, then
/// confirm. Both act on the whole account, so they take the same kind of
/// typed guard as Panic rather than two clicks on one spot.
#[component]
fn NarrowSweepCard(
    sweep: api::NarrowSweep,
    title: &'static str,
    body: &'static str,
    disabled: bool,
    on_settled: EventHandler<()>,
) -> Element {
    let mut armed = use_signal(|| false);
    let mut typed = use_signal(String::new);
    let mut running = use_signal(|| false);
    let mut outcome = use_signal(|| Option::<PanicOutcome>::None);
    let csrf = use_csrf_token();
    let phrase = narrow_phrase(sweep);
    let phrase_ok = typed() == phrase;
    let fire = move |_| {
        // Synchronous, first: `running` is set before any spawn, so a second
        // click in the same frame returns here even though the button has not
        // re-rendered as disabled yet.
        if running() || typed() != phrase {
            return;
        }
        running.set(true);
        let token = csrf.clone();
        spawn(async move {
            let o = api::admin_narrow_sweep(sweep, token)
                .await
                .unwrap_or(PanicOutcome::Unreachable);
            outcome.set(Some(o));
            running.set(false);
            armed.set(false);
            typed.set(String::new());
            on_settled.call(());
        });
    };
    let input_id = match sweep {
        api::NarrowSweep::CancelAllOrders => "narrow-cancel-phrase",
        api::NarrowSweep::FlattenAllPositions => "narrow-flatten-phrase",
    };
    rsx! {
        div { class: "flex flex-col gap-3 rounded-xl border border-slate-200 bg-white p-4",
            h3 { class: "text-sm font-semibold text-slate-900", "{title}" }
            p { class: "text-[13px] leading-relaxed text-slate-600", "{body}" }
            if armed() {
                label { r#for: input_id, class: "flex flex-col gap-1 text-[13px] text-slate-700",
                    span {
                        "Type "
                        span { class: "font-mono font-semibold", "{phrase}" }
                        " to confirm"
                    }
                    input {
                        id: input_id,
                        r#type: "text",
                        autocomplete: "off",
                        spellcheck: "false",
                        class: "rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 font-mono text-sm text-slate-900",
                        disabled: running(),
                        value: "{typed}",
                        oninput: move |e| typed.set(e.value()),
                    }
                }
            }
            div { class: "flex flex-wrap gap-2",
                if armed() {
                    button {
                        r#type: "button",
                        class: crate::components::ui::BTN_DANGER,
                        disabled: disabled || running() || !phrase_ok,
                        onclick: fire,
                        if running() { "Working…" } else { "Confirm: {title.to_lowercase()} now" }
                    }
                    button {
                        r#type: "button",
                        class: crate::components::ui::BTN_SECONDARY,
                        disabled: running(),
                        onclick: move |_| {
                            armed.set(false);
                            typed.set(String::new());
                        },
                        "Keep"
                    }
                } else {
                    button {
                        r#type: "button",
                        class: crate::components::ui::BTN_DANGER_OUTLINE,
                        disabled,
                        onclick: move |_| {
                            outcome.set(None);
                            typed.set(String::new());
                            armed.set(true);
                        },
                        "{title}…"
                    }
                }
            }
            match outcome() {
                Some(PanicOutcome::Swept(report)) => rsx! {
                    NarrowSweptView { sweep, report }
                },
                Some(o) => rsx! {
                    PanicOutcomeView { outcome: o }
                },
                None => rsx! {},
            }
        }
    }
}

/// A narrower sweep's report: its own alert (see [`narrow_headline`]), every
/// error, then what was cancelled or closed, for the record.
#[component]
fn NarrowSweptView(sweep: api::NarrowSweep, report: PanicReport) -> Element {
    let (tone, title, text) = narrow_headline(sweep, &report);
    rsx! {
        if tone == NarrowTone::Alarm {
            div {
                role: "alert",
                class: "rounded-lg border-2 border-red-700 bg-red-50 p-4 text-red-900",
                p { class: "mb-1 text-sm font-bold uppercase tracking-wide", "{title}" }
                p { class: "text-sm", "{text}" }
            }
        } else {
            div {
                role: "status",
                class: "rounded-lg border border-slate-300 bg-slate-50 p-4 text-slate-800",
                p { class: "mb-1 text-sm font-semibold", "{title}" }
                p { class: "text-sm", "{text}" }
            }
        }
        if !report.errors.is_empty() {
            div { class: "rounded-md border border-red-300 bg-white p-3",
                h4 { class: "mb-1 text-xs font-semibold text-red-800", "Errors ({report.errors.len()})" }
                ul { class: "space-y-1",
                    for (i , e) in report.errors.iter().enumerate() {
                        li { key: "{i}", class: "font-mono text-xs text-red-900", "{error_line(e)}" }
                    }
                }
            }
        }
        match sweep {
            api::NarrowSweep::CancelAllOrders => rsx! {
                if !report.canceled.is_empty() {
                    ul { class: "space-y-1 rounded-md border border-slate-200 bg-white p-3",
                        for (i , c) in report.canceled.iter().enumerate() {
                            li { key: "{i}", class: "font-mono text-xs text-slate-800", "{c.broker_order_id}: {c.status}" }
                        }
                    }
                }
            },
            api::NarrowSweep::FlattenAllPositions => rsx! {
                if !report.flattened.is_empty() {
                    ul { class: "space-y-1 rounded-md border border-slate-200 bg-white p-3",
                        for (i , f) in report.flattened.iter().enumerate() {
                            li { key: "{i}", class: "font-mono text-xs text-slate-800",
                                "{f.instrument_id}: qty {f.qty}, submission status \"{f.status}\""
                            }
                        }
                    }
                }
            },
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
        // `confirm::PanicPhase`'s doc). Three states, not two (Critical 1,
        // Task 4 review): `Unclear` gets the SAME alarming red treatment as
        // `Unprotected`, never the calm green — see [`SweepBannerState`]'s
        // doc for why an empty `unprotected` is not by itself good news.
        match sweep_banner_state(&report) {
            SweepBannerState::Unprotected => rsx! {
                div {
                    role: "alert",
                    class: "mb-6 rounded-lg border-4 border-red-700 bg-red-100 p-6 text-red-900",
                    p { class: "mb-2 text-lg font-extrabold uppercase tracking-wide",
                        "Unprotected positions"
                    }
                    p { class: "text-base font-semibold", "{unprotected_headline(&report)}" }
                }
            },
            SweepBannerState::Unclear => rsx! {
                div {
                    role: "alert",
                    class: "mb-6 rounded-lg border-4 border-red-700 bg-red-100 p-6 text-red-900",
                    p { class: "mb-2 text-lg font-extrabold uppercase tracking-wide",
                        "Not a confirmed clean sweep"
                    }
                    p { class: "text-base font-semibold", "{unprotected_headline(&report)}" }
                }
            },
            SweepBannerState::Clean => rsx! {
                div {
                    role: "status",
                    class: "mb-6 rounded-lg border-2 border-emerald-600 bg-emerald-50 p-6 text-emerald-900",
                    p { class: "text-lg font-bold", "Clean sweep" }
                    p { "{unprotected_headline(&report)}" }
                }
            },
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

/// One history row's status, in the past tense, and whether it is alarming.
/// Never "Clean sweep": that phrase is for the report on screen right now.
pub(crate) fn historical_summary(rec: &crate::admin::history::SweepRecord) -> (bool, String) {
    use crate::admin::history::SweepRecord;
    match rec {
        SweepRecord::Panic { report, .. } => match sweep_banner_state(report) {
            SweepBannerState::Unprotected => (
                true,
                format!(
                    "Left {} position(s) possibly without a broker-held stop at the time: {}.",
                    report.unprotected.len(),
                    report.unprotected.join(", ")
                ),
            ),
            SweepBannerState::Unclear => (
                true,
                "Did not complete cleanly: nothing could be confirmed safe at the time.".to_string(),
            ),
            SweepBannerState::Clean => (
                false,
                "No position beyond dust was left without a stop at the time.".to_string(),
            ),
        },
        SweepRecord::Narrow { sweep, report, .. } => {
            let (tone, title, _) = narrow_headline(*sweep, report);
            (
                tone == NarrowTone::Alarm,
                format!(
                    "{title} · {} cancelled, {} close(s) sent, {} error(s)",
                    report.canceled.len(),
                    report.flattened.len(),
                    report.errors.len()
                ),
            )
        }
        SweepRecord::PanicNoCompletion { .. } => (
            true,
            "No completion recorded: still running, or interrupted (restart or deploy). Check the broker."
                .to_string(),
        ),
        SweepRecord::Unreadable { .. } => (
            true,
            "This record could not be read. It is NOT a clean sweep.".to_string(),
        ),
    }
}

/// Sweep history (gap #82): every recorded sweep on this account, from any
/// browser, device or the MCP tools. Re-read when a sweep on this page
/// settles (`refresh`) and on demand.
#[component]
fn SweepHistory(refresh: u32) -> Element {
    let mut res = use_resource(use_reactive!(|(refresh,)| async move {
        let _ = refresh;
        api::admin_actions(SWEEP_HISTORY_LIMIT).await
    }));
    rsx! {
        div { class: "mb-6",
            div { class: "mb-2 flex items-center gap-3",
                h2 { class: "text-base font-semibold text-slate-900", "Sweep history" }
                button {
                    r#type: "button",
                    class: crate::components::ui::BTN_ROW,
                    onclick: move |_| res.restart(),
                    "Refresh"
                }
            }
            match res() {
                None => rsx! {
                    p { class: "text-sm text-slate-500", role: "status", "Loading sweep history…" }
                },
                Some(Err(_)) => rsx! {
                    p { class: "rounded-md bg-amber-50 p-3 text-sm text-amber-900", role: "status",
                        "Sweep history could not be loaded. That is not the same as no sweeps; check the broker."
                    }
                },
                Some(Ok(list)) => rsx! {
                    SweepHistoryTable { list, now_ms: crate::admin::persist::now_ms() }
                },
            }
        }
    }
}

const SWEEP_HISTORY_LIMIT: u32 = 50;

#[component]
pub(crate) fn SweepHistoryTable(list: api::AdminActionList, now_ms: f64) -> Element {
    let records = crate::admin::history::classify(&list.actions);
    let entries = records.len();
    let shown = list.actions.len();
    rsx! {
        p { class: "mb-2 text-xs text-slate-500",
            "Account-wide: emergency sweeps recorded on this account from any browser, device or the MCP tools, newest first. Not complete: a sweep whose audit write failed, or a cancel-all / close-all interrupted by a restart, leaves no record. Each entry describes the account when it was recorded, not now. {entries} entries from the newest {shown} of {list.total} audit records (Close everything writes two: its start and its completion)."
        }
        if records.is_empty() {
            p { class: "text-sm text-slate-500", "No emergency sweep has been recorded on this account." }
        }
        ul { class: "divide-y divide-slate-200 rounded-xl border border-slate-200 bg-white",
            for rec in records.iter() {
                {
                    let row = rec.row().clone();
                    let (alarming, line) = historical_summary(rec);
                    let age = crate::admin::history::recorded_age(row.ts_ns, now_ms);
                    let age_text = age.clone().map(|a| format!(" {a}")).unwrap_or_default();
                    rsx! {
                        li { key: "{row.id}", class: "px-4 py-3 text-sm",
                            div { class: "flex flex-wrap items-baseline gap-x-3 gap-y-1",
                                span { class: "font-mono text-xs text-slate-500",
                                    "{crate::components::ui::format_et(row.ts_ns)}"
                                    if let Some(a) = &age { " · {a}" }
                                }
                                span { class: "font-semibold text-slate-900",
                                    "{crate::admin::history::action_label(&row.action)}"
                                }
                                // A text node: the actor is verbatim, MCP caller included.
                                span { class: "text-slate-600", "by {row.username}" }
                            }
                            p {
                                class: if alarming { "mt-1 font-medium text-red-800" } else { "mt-1 text-slate-700" },
                                "{line}"
                            }
                            details { class: "mt-1",
                                summary { class: "cursor-pointer text-xs text-slate-500", "Details" }
                                p { class: "mt-1 text-xs font-semibold text-amber-800",
                                    "Recorded{age_text}. Positions may have changed since. This is not current state."
                                }
                                HistoryDetail { rec: rec.clone() }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn HistoryDetail(rec: crate::admin::history::SweepRecord) -> Element {
    use crate::admin::history::SweepRecord;
    let report = match &rec {
        SweepRecord::Panic { report, .. } | SweepRecord::Narrow { report, .. } => {
            Some(report.clone())
        }
        _ => None,
    };
    let raw = match &rec {
        SweepRecord::Unreadable { raw, .. } => Some(raw.clone()),
        _ => None,
    };
    rsx! {
        if let Some(raw) = raw {
            pre { class: "mt-1 overflow-x-auto rounded bg-slate-50 p-2 text-xs text-slate-700", "{raw}" }
        }
        if let Some(r) = report {
            ul { class: "mt-1 space-y-0.5 text-xs text-slate-700",
                if !r.unprotected.is_empty() {
                    li { class: "text-red-800",
                        "Possibly without a stop at the time: {r.unprotected.join(\", \")}"
                    }
                }
                li { "{r.canceled.len()} order(s) cancelled" }
                for f in r.flattened.iter() {
                    li { key: "{f.instrument_id}", "Close {f.instrument_id} {f.qty}: {f.status}" }
                }
                for (i , e) in r.errors.iter().enumerate() {
                    li { key: "{i}", class: "text-red-800",
                        "{e.scope} · {error_instrument(e)} · {e.error}"
                    }
                }
            }
        }
    }
}

fn error_instrument(e: &crate::admin::panic::ErrorItem) -> String {
    e.instrument_id
        .clone()
        .unwrap_or_else(|| "(no instrument)".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn history_row(
        id: i64,
        action: &str,
        username: &str,
        result: serde_json::Value,
    ) -> api::AdminActionView {
        api::AdminActionView {
            id,
            action: action.into(),
            username: username.into(),
            ts_ns: 1_700_000_000_000_000_000,
            result,
        }
    }

    fn render_history(rows: Vec<api::AdminActionView>, total: i64) -> String {
        crate::testing::render(
            SweepHistoryTable,
            SweepHistoryTableProps {
                list: api::AdminActionList {
                    total,
                    actions: rows,
                },
                now_ms: 0.0,
            },
        )
    }

    #[test]
    fn sweep_history_says_what_it_covers_and_is_never_an_alert() {
        let clean =
            serde_json::json!({"canceled": [], "flattened": [], "errors": [], "unprotected": []});
        let html = render_history(
            vec![
                history_row(
                    3,
                    "cancel_all",
                    "it-service (caller: mcp-server)",
                    clean.clone(),
                ),
                history_row(2, "panic", "admin", serde_json::json!({"unexpected": true})),
                history_row(
                    1,
                    "panic_started",
                    "admin",
                    serde_json::json!({"status": "started"}),
                ),
            ],
            7,
        );
        assert!(html.contains("Account-wide"), "{html}");
        // Three audit rows, two entries: the start folds into its completion.
        assert!(
            html.contains("2 entries from the newest 3 of 7 audit records"),
            "{html}"
        );
        assert!(html.contains("This is not current state."), "{html}");
        assert!(
            html.contains("it-service (caller: mcp-server)"),
            "MCP actor verbatim: {html}"
        );
        assert!(
            !html.contains("role=\"alert\""),
            "history never alerts: {html}"
        );
        assert!(html.contains("It is NOT a clean sweep."), "{html}");
        assert!(!html.contains("Clean sweep:"), "{html}");
        // id 1 pairs with the unreadable id 2: a completion WAS recorded,
        // so it never reads as interrupted.
        assert!(!html.contains("No completion recorded"), "{html}");
    }

    #[test]
    fn sweep_history_empty_and_escaped() {
        let html = render_history(vec![], 0);
        assert!(
            html.contains("No emergency sweep has been recorded on this account."),
            "{html}"
        );
        let report = serde_json::json!({"canceled": [], "flattened": [], "unprotected": ["AAPL.US"],
            "errors": [{"scope": "flatten", "instrument_id": "AAPL.US", "error": "<script>x</script>"}]});
        let html = render_history(vec![history_row(1, "panic", "admin", report)], 1);
        assert!(
            !html.contains("<script>x</script>"),
            "server text is a text node: {html}"
        );
        assert!(
            html.contains("possibly without a broker-held stop at the time: AAPL.US"),
            "{html}"
        );
    }

    #[test]
    fn a_clean_sweep_headline_says_clean_and_names_no_ids() {
        let line = unprotected_headline(&PanicReport::default());
        assert!(line.to_lowercase().contains("clean"), "{line}");
        // Strengthened (Task 4 review, Minor 2): the old assertion only
        // checked for the word "clean" and would have passed even if this
        // branch started interpolating an id or a count into the message.
        // A truly clean report names ZERO positions -- assert the exact
        // fixed string so any future drift toward naming something here is
        // caught immediately, not just toward dropping the word "clean".
        assert_eq!(
            line,
            "Clean sweep: no open broker position beyond dust was left without a stop. Small \
             residual quantities are not reported here and their stops were cancelled, and this \
             does not by itself confirm any individual close filled — check the orders below."
        );
    }

    /// **B5-BL7.** The `Clean` line is the only positive safety claim this
    /// screen ever makes, and it is only sound because `panic_all` takes a
    /// SECOND broker-truth read after the mop-up. web-ui cannot check that, so
    /// what it can do is refuse to claim more than the report supports.
    ///
    /// The old wording said every touched position "was fully closed" — a
    /// claim about *fills*, which the report does not carry, and which sat
    /// directly above a section saying the opposite about the same sweep
    /// ("submission status, not proof of a fill").
    #[test]
    fn the_clean_headline_does_not_claim_positions_were_closed_or_filled() {
        let line = unprotected_headline(&PanicReport::default()).to_lowercase();
        assert!(
            !line.contains("fully closed"),
            "the report carries no fill evidence, so this must not claim one: {line}"
        );
        assert!(!line.contains("filled."), "{line}");
    }

    /// The other half of B5-BL7: the claim holds only *beyond dust*. A residual
    /// inside `naked_residual_shortfall`'s tolerance is never named in
    /// `unprotected` AND its stops were cancelled, so a reader who takes
    /// "nothing is unprotected" literally is wrong in exactly the direction
    /// that costs money.
    #[test]
    fn the_clean_headline_states_the_dust_carve_out_and_points_at_the_orders() {
        let line = unprotected_headline(&PanicReport::default()).to_lowercase();
        assert!(line.contains("dust"), "{line}");
        assert!(line.contains("residual"), "{line}");
        assert!(
            line.contains("orders below"),
            "the fill question must be redirected, not answered: {line}"
        );
    }

    // ---- B5-BL5: the five variants, RENDERED ---------------------------
    //
    // `SessionExpired`, `Forbidden`, `Unavailable`, `Unreadable` and
    // `Unreachable` were unit-tested at the classifier and copy level but had
    // never been displayed by any live run -- reaching four of them needs a
    // broken session, a non-admin, a disarmed deployment or a dead core-api,
    // none of which a paper run stages. `crate::testing` renders them without
    // needing any of that.

    fn report_with(canceled: usize, flattened: usize, errors: usize) -> PanicReport {
        serde_json::from_value(serde_json::json!({
            "canceled": (0..canceled).map(|i| serde_json::json!({"broker_order_id": format!("o{i}"), "status": "canceled"})).collect::<Vec<_>>(),
            "flattened": (0..flattened).map(|i| serde_json::json!({"instrument_id": format!("I{i}.US"), "qty": "1", "status": "accepted", "broker_order_id": null})).collect::<Vec<_>>(),
            "errors": (0..errors).map(|i| serde_json::json!({"scope": "cancel", "instrument_id": null, "error": format!("e{i}")})).collect::<Vec<_>>(),
            "unprotected": [],
        }))
        .expect("fixture parses")
    }

    #[test]
    fn a_clean_cancel_all_never_reads_as_a_clean_sweep() {
        // Security review, 2026-10-08: core-api always sends `unprotected: []`
        // for the narrow sweeps, so reusing the Panic banner turned a
        // cancel-all that just removed every stop into "Clean sweep".
        let r = report_with(3, 0, 0);
        assert_eq!(sweep_banner_state(&r), SweepBannerState::Clean, "the trap");
        let (tone, title, text) = narrow_headline(api::NarrowSweep::CancelAllOrders, &r);
        assert_eq!(tone, NarrowTone::Alarm);
        assert_eq!(title, "Stops removed");
        assert!(text.contains("3 order(s) cancelled"));
        assert!(text.contains("no broker-held exit"));
        assert!(!text.to_lowercase().contains("clean"));
    }

    #[test]
    fn a_flatten_all_says_submitted_not_filled_and_counts_failures() {
        let (_, title, text) =
            narrow_headline(api::NarrowSweep::FlattenAllPositions, &report_with(0, 2, 1));
        assert_eq!(title, "Closes submitted, not confirmed");
        assert!(text.contains("2 close(s) sent"));
        assert!(text.contains("not a fill"));
        assert!(text.contains("1 close(s) were refused or failed"));
    }

    #[test]
    fn a_narrow_report_claims_only_what_it_proves() {
        // Second-round review, 2026-10-08: errors-only and lost-task reports
        // used to read "Stops removed" / "positions are still open".
        let cancel = api::NarrowSweep::CancelAllOrders;
        let flatten = api::NarrowSweep::FlattenAllPositions;

        // A failed DELETE /v2/orders: nothing cancelled, one error.
        let (tone, title, text) = narrow_headline(cancel, &report_with(0, 0, 1));
        assert_eq!((tone, title), (NarrowTone::Alarm, "Not completed"));
        assert!(text.contains("may still be resting"), "{text}");
        assert!(!text.contains("Every protective stop"), "{text}");

        // Nothing at the broker: quiet, and says no stop was removed.
        let (tone, title, _) = narrow_headline(cancel, &report_with(0, 0, 0));
        assert_eq!((tone, title), (NarrowTone::Quiet, "Nothing to cancel"));
        let (tone, title, _) = narrow_headline(flatten, &report_with(0, 0, 0));
        assert_eq!((tone, title), (NarrowTone::Quiet, "Nothing to close"));

        // A lost sweep task: unknown, for either sweep, whatever else it says.
        let mut lost = report_with(2, 0, 0);
        lost.errors.push(crate::admin::panic::ErrorItem {
            scope: "flatten_all_task".into(),
            instrument_id: None,
            error: "outcome UNKNOWN".into(),
        });
        for sweep in [cancel, flatten] {
            let (tone, title, text) = narrow_headline(sweep, &lost);
            assert_eq!((tone, title), (NarrowTone::Alarm, "Outcome unknown"));
            assert!(text.contains("nothing here is confirmed"), "{text}");
        }
    }

    #[test]
    fn a_refetch_error_keeps_confirmed_admin_access_but_false_revokes_it() {
        assert_eq!(admin_gate_latched(Some(None), true), AdminGate::Allowed);
        assert_eq!(admin_gate_latched(Some(None), false), AdminGate::Denied);
        assert_eq!(
            admin_gate_latched(Some(Some(false)), true),
            AdminGate::Denied
        );
        assert_eq!(admin_gate_latched(None, true), AdminGate::Checking);
    }

    #[test]
    fn each_narrow_sweep_has_its_own_phrase_distinct_from_panic() {
        let a = narrow_phrase(api::NarrowSweep::CancelAllOrders);
        let b = narrow_phrase(api::NarrowSweep::FlattenAllPositions);
        assert_ne!(a, b);
        assert_ne!(a, confirm::REQUIRED_PHRASE);
        assert_ne!(b, confirm::REQUIRED_PHRASE);
    }

    fn view(outcome: PanicOutcome) -> String {
        crate::testing::render(PanicOutcomeView, PanicOutcomeViewProps { outcome })
    }

    /// The three that must never read as "nothing happened": each says plainly
    /// whether anything was sent, because that is the operator's next decision.
    #[test]
    fn the_refused_variants_all_say_nothing_was_sent() {
        for outcome in [
            PanicOutcome::SessionExpired,
            PanicOutcome::Forbidden,
            PanicOutcome::Unavailable,
        ] {
            let out = view(outcome.clone());
            assert!(
                out.to_lowercase().contains("nothing was sent"),
                "{outcome:?} must state that nothing was sent: {out}"
            );
            assert!(out.contains("role=\"alert\""), "{outcome:?}: {out}");
        }
    }

    /// **The two that matter most.** `Unreadable` and `Unreachable` mean the
    /// sweep's effect is UNKNOWN. Rendering either as though nothing happened
    /// is the exact failure this screen's brief bans, so they must not claim
    /// nothing was sent -- the opposite assertion from the three above.
    #[test]
    fn the_unknown_variants_never_claim_nothing_was_sent() {
        for outcome in [PanicOutcome::Unreadable, PanicOutcome::Unreachable] {
            let out = view(outcome.clone());
            assert!(
                !out.to_lowercase().contains("nothing was sent"),
                "{outcome:?} must not claim nothing was sent -- its effect is \
                 unknown: {out}"
            );
            assert!(out.contains("role=\"alert\""), "{outcome:?}: {out}");
        }
    }

    /// `AlreadyRunning` is informational, never a disaster (`outcome_is_alarming`),
    /// and it renders the server's own message as a TEXT node -- this screen's
    /// one sanctioned verbatim-server-string exception, which must never become
    /// markup.
    #[test]
    fn already_running_is_a_status_and_escapes_the_server_message() {
        let out = view(PanicOutcome::AlreadyRunning {
            message: "<img src=x onerror=alert(1)>".to_string(),
        });
        assert!(out.contains("role=\"status\""), "{out}");
        assert!(!out.contains("role=\"alert\""), "{out}");
        assert!(
            !out.contains("<img"),
            "a server string must be escaped, never markup: {out}"
        );
        // dioxus-ssr emits numeric entities (`&#60;`), not named ones -- assert
        // on the escaping having HAPPENED rather than on a particular spelling.
        assert!(
            out.contains("&#60;img") || out.contains("&lt;img"),
            "the message must still be shown, escaped: {out}"
        );
        // NB: the literal text `onerror=alert(1)` is still present, and that
        // is correct -- inside a text node it is inert. What must never appear
        // is an actual `<img` ELEMENT, which the assertion above covers.
    }

    /// Every variant renders something. A silent branch on this screen is the
    /// "reads as nothing happened" failure by another route.
    #[test]
    fn no_outcome_variant_renders_empty() {
        for outcome in [
            PanicOutcome::Swept(PanicReport::default()),
            PanicOutcome::AlreadyRunning {
                message: "busy".into(),
            },
            PanicOutcome::SessionExpired,
            PanicOutcome::Forbidden,
            PanicOutcome::Unavailable,
            PanicOutcome::Unreadable,
            PanicOutcome::Unreachable,
        ] {
            let out = view(outcome.clone());
            assert!(
                out.trim().len() > 40,
                "{outcome:?} rendered nothing: {out:?}"
            );
        }
    }

    /// **B5-BL2.** "We have not asked yet" must not render as "we asked and
    /// the answer was no" — while still refusing, because granting access to a
    /// destructive account-wide action on an unknown is the dangerous
    /// direction.
    #[test]
    fn an_unresolved_capabilities_fetch_is_checking_not_denied() {
        assert_eq!(admin_gate(None), AdminGate::Checking);
    }

    #[test]
    fn every_answer_that_is_not_a_positive_true_still_refuses() {
        // The fail-closed posture, pinned so the B5-BL2 fix cannot drift into
        // relaxing it: only `Some(Some(true))` is allowed through, and a fetch
        // that ERRORED is denied rather than treated as still loading (it is a
        // real answer about our ability to establish access).
        assert_eq!(admin_gate(Some(Some(false))), AdminGate::Denied);
        assert_eq!(admin_gate(Some(None)), AdminGate::Denied);
        assert_eq!(admin_gate(Some(Some(true))), AdminGate::Allowed);
    }

    #[test]
    fn an_unprotected_headline_names_the_count_and_every_id() {
        let report = PanicReport {
            unprotected: vec!["BTC-USD.X".to_string(), "AAPL.US".to_string()],
            ..Default::default()
        };
        let line = unprotected_headline(&report);
        assert!(line.contains('2'), "{line}");
        assert!(line.contains("BTC-USD.X"), "{line}");
        assert!(line.contains("AAPL.US"), "{line}");
    }

    #[test]
    fn sweep_banner_state_prioritizes_unprotected_over_unrelated_errors() {
        // A report can carry both a named unprotected instrument and an
        // unrelated error; the named list is the more specific, more
        // actionable fact and must win the banner.
        let report = PanicReport {
            unprotected: vec!["BTC-USD.X".into()],
            errors: vec![ErrorItem {
                scope: "cancel".into(),
                instrument_id: Some("AAPL.US".into()),
                error: "some cancel failed".into(),
            }],
            ..Default::default()
        };
        assert_eq!(sweep_banner_state(&report), SweepBannerState::Unprotected);
    }

    #[test]
    fn sweep_banner_state_is_unclear_when_unprotected_is_empty_but_errors_are_not() {
        // The exact shape core-api's task_lost() and enumeration_failure()
        // both return, and specifically to mean "we do not know" -- see
        // SweepBannerState's own doc.
        let report = PanicReport {
            errors: vec![ErrorItem {
                scope: "panic_task".into(),
                instrument_id: None,
                error: "task lost".into(),
            }],
            ..Default::default()
        };
        assert_eq!(sweep_banner_state(&report), SweepBannerState::Unclear);
    }

    #[test]
    fn sweep_banner_state_is_clean_only_when_both_lists_are_empty() {
        assert_eq!(
            sweep_banner_state(&PanicReport::default()),
            SweepBannerState::Clean
        );
    }

    #[test]
    fn the_unclear_headline_names_no_specific_position_and_denies_a_clean_sweep() {
        let report = PanicReport {
            errors: vec![ErrorItem {
                scope: "flatten".into(),
                instrument_id: None,
                error: "ledger could not be read".into(),
            }],
            ..Default::default()
        };
        let line = unprotected_headline(&report);
        let lower = line.to_lowercase();
        assert!(
            lower.contains("not") && lower.contains("clean"),
            "must explicitly deny being a clean sweep: {line}"
        );
        assert!(
            !lower.starts_with("clean sweep"),
            "must not open with the clean-sweep claim: {line}"
        );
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
    fn a_swept_outcome_with_nothing_unprotected_and_no_errors_is_not_alarming() {
        // The only genuinely clean case: both lists empty.
        let clean = PanicOutcome::Swept(PanicReport::default());
        assert!(!outcome_is_alarming(&clean));
    }

    #[test]
    fn a_swept_outcome_naming_an_unprotected_position_is_alarming() {
        let dirty = PanicOutcome::Swept(PanicReport {
            unprotected: vec!["BTC-USD.X".into()],
            ..Default::default()
        });
        assert!(outcome_is_alarming(&dirty));
    }

    #[test]
    fn critical_1_an_empty_unprotected_list_with_errors_present_is_still_alarming() {
        // Task 4 review, Critical 1. The old version of this suite used
        // `PanicReport::default()` for its only "clean" case and never
        // exercised empty-unprotected-with-errors at all, so a version of
        // `outcome_is_alarming` reading only `has_unprotected()` passed
        // every test here while rendering a positive "Clean sweep" claim on
        // a report that proves the opposite. This is core-api's
        // `task_lost()` shape verbatim (`core-api/src/admin/panic.rs:207`):
        // `unprotected: []` because the sweep's own outcome is UNKNOWN, not
        // because anything was confirmed safe.
        let lost = PanicOutcome::Swept(PanicReport {
            unprotected: vec![],
            errors: vec![ErrorItem {
                scope: "panic_task".into(),
                instrument_id: None,
                error: "panic sweep task did not complete (JoinError::Panic); its outcome is \
                        UNKNOWN, not clean -- it may have cancelled protective orders on some \
                        positions and not closed them before it was lost. Check open positions \
                        and orders on the broker directly; do not assume any position is still \
                        protected until you have."
                    .into(),
            }],
            ..Default::default()
        });
        assert!(
            outcome_is_alarming(&lost),
            "an empty unprotected list with errors present must still be alarming -- empty \
             here means UNKNOWN, not clean"
        );
    }

    #[test]
    fn critical_1_an_enumeration_failure_shaped_report_is_still_alarming() {
        // The other real path into the same empty-unprotected-with-errors
        // shape: core-api's enumeration_failure() (the sweep never started
        // because the ledger could not be read), scope "flatten", not
        // "panic_task" -- see the Minor 1 fix on error_line/ErrorItem's doc.
        let unreadable_ledger = PanicOutcome::Swept(PanicReport {
            unprotected: vec![],
            errors: vec![ErrorItem {
                scope: "flatten".into(),
                instrument_id: None,
                error: "db::net_positions: connection reset".into(),
            }],
            ..Default::default()
        });
        assert!(outcome_is_alarming(&unreadable_ledger));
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

#[cfg(test)]
mod b5bl9_banner_tests {
    use super::{sweep_banner_state, SweepBannerState};
    use crate::admin::panic::PanicReport;

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// B5-BL9's whole point. Ledger dust the broker does not hold must stop
    /// raising the screen's loudest alarm -- an alarm meaning "money is exposed
    /// right now" that fires on every fee-shaved crypto round trip is one an
    /// operator learns to skim past.
    #[test]
    fn confirmed_flat_alone_is_not_the_unprotected_alarm() {
        let report = PanicReport {
            confirmed_flat: ids(&["BTC-USD.X"]),
            ..Default::default()
        };
        assert_ne!(sweep_banner_state(&report), SweepBannerState::Unprotected);
    }

    /// ...but it is still not a confirmed CLEAN sweep when a close was refused.
    /// In practice core-api leaves the `flatten` error in place, and that error
    /// is what keeps this honest.
    #[test]
    fn a_refused_close_is_never_rendered_clean_even_when_confirmed_flat() {
        let report = PanicReport {
            confirmed_flat: ids(&["BTC-USD.X"]),
            errors: vec![crate::admin::panic::ErrorItem {
                scope: "flatten".to_string(),
                instrument_id: Some("BTC-USD.X".to_string()),
                error: "nothing closeable".to_string(),
            }],
            ..Default::default()
        };
        assert_eq!(sweep_banner_state(&report), SweepBannerState::Unclear);
    }

    /// The structural guarantee. `unconfirmed` must force a non-Clean banner on
    /// its OWN, not because a paired error happens to exist -- otherwise the day
    /// core-api stops emitting that error, "we could not check whether these are
    /// exposed" renders as a green clean sweep. That is the B5 Critical.
    #[test]
    fn unconfirmed_forces_a_non_clean_banner_without_any_error() {
        let report = PanicReport {
            unconfirmed: ids(&["BTC-USD.X"]),
            ..Default::default()
        };
        assert_eq!(
            sweep_banner_state(&report),
            SweepBannerState::Unclear,
            "an unknown state must never render as Clean"
        );
    }

    /// A genuinely exposed position still wins over everything else.
    #[test]
    fn unprotected_still_takes_priority() {
        let report = PanicReport {
            unprotected: ids(&["AAPL.US"]),
            confirmed_flat: ids(&["BTC-USD.X"]),
            unconfirmed: ids(&["ETH-USD.X"]),
            ..Default::default()
        };
        assert_eq!(sweep_banner_state(&report), SweepBannerState::Unprotected);
    }

    /// And a truly empty report is still Clean -- this must not become
    /// permanently Unclear.
    #[test]
    fn an_empty_report_is_still_clean() {
        assert_eq!(
            sweep_banner_state(&PanicReport::default()),
            SweepBannerState::Clean
        );
    }
}
