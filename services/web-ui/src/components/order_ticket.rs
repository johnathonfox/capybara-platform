//! The order ticket: the first surface in this app that can move money.
//!
//! It owns the **draft** and nothing else. The phase, the idempotency key, the
//! double-submit guard and the network call all live outside it —
//! [`crate::order::state`] and [`crate::screens::trading`] — so the guard has
//! one home and the reviewed snapshot can never be substituted from a live
//! form. `ReadSignal<TicketPhase>` comes down; `EventHandler`s go up. No
//! writable `Signal` is ever handed to a child.
//!
//! # Structural safety rules
//!
//! - **There is no `<form>` element here.** A form gives the browser a native
//!   submit path, and Dioxus 0.7.9 does not intercept submits — the rsx
//!   `prevent_default` attribute is a deprecated no-op
//!   (`dioxus-html-0.7.9/src/attribute_groups.rs:219-221`). That was a live
//!   password-in-the-URL bug on the login screen (spec finding L1). Removing
//!   the element removes the class of bug rather than defending against it.
//! - **Every button is `r#type: "button"` with an explicit `onclick`.** A
//!   `type="submit"` confirm would let Enter-Enter place a live order from a
//!   text field.
//! - **Inputs disable the moment the order is under review** ([`inputs_disabled`]),
//!   so the operator cannot edit behind a review panel and confirm something
//!   they never saw.
//! - **The confirm affordance is an inline expanding panel, never an overlay
//!   modal.** Dioxus 0.7.9 ships no focus trap, and native `<dialog>` only gets
//!   modal semantics from a JS `showModal()` call.
//! - **`violation.message` is a text node.** No `dangerous_inner_html` on this
//!   screen. Rejection panels never auto-dismiss.
//! - **`disabled:` on the confirm button is display, not the guard.** It only
//!   takes effect after a re-render, so two clicks in one animation frame both
//!   see it enabled. [`crate::order::state::begin_submit`] is the correctness
//!   mechanism, and it lives one level up in [`crate::screens::trading`] — this
//!   component never touches the phase, only requests transitions via
//!   `on_confirm: EventHandler<()>`, which deliberately carries no payload so
//!   there is nothing here for a caller to substitute the snapshot with.
//!
//! # Money
//!
//! Every price and quantity in the review panel renders the request's own
//! string verbatim. The `Decimal` values from [`crate::order::geometry`] are
//! shown beside them as *recomputed* figures and never written back into the
//! request (CLAUDE.md principle #4).

use dioxus::prelude::*;

use crate::order::geometry::RecomputedGeometry;
use crate::order::state::{ReviewedOrder, SubmitOutcome, TicketPhase, Violation};
use crate::order::ticket::{
    instrument_choices, validate_draft, DerivedTif, OrderDraft, SizeMode, ORDER_TYPES, SIDES,
    TIME_IN_FORCES,
};

/// The note that makes a silent server-side coercion visible (spec finding I4).
///
/// `submit/order.rs:33-38` rewrites `time_in_force` to `"gtc"` for any crypto
/// instrument on the way to Alpaca, and stores the *pre-mapping* value in
/// `order_submissions.request`, so without this note the coercion is invisible
/// on screen *and* in the audit trail. Reviewing "BTC-USD.X market DAY" and
/// then having a GTC order rest overnight is the *never trust stated numbers*
/// failure the legacy system taught.
pub fn tif_note(tif: &DerivedTif) -> Option<String> {
    let requested = tif.coerced_from.as_deref()?;
    Some(format!(
        "Time in force will be sent as {}, not {}. Crypto orders are always \
         GTC at the broker — core-api coerces them regardless of what is asked \
         for, so a DAY crypto order would rest overnight.",
        tif.effective, requested
    ))
}

/// The warning for legs on the wrong sides for this direction. Mirrors the
/// server's own `BadBracketLeg` geometry check, which will reject the order —
/// showing it here saves a round trip and, more importantly, explains it.
pub fn geometry_warning(g: &RecomputedGeometry) -> Option<&'static str> {
    if g.inverted {
        Some(
            "Bracket geometry is inverted for this side: a buy needs its \
             take-profit ABOVE its stop-loss, a sell needs it BELOW. core-api \
             will reject this.",
        )
    } else {
        None
    }
}

/// Whether the draft inputs are frozen. True for every phase but `Editing`.
pub fn inputs_disabled(phase: &TicketPhase) -> bool {
    !matches!(phase, TicketPhase::Editing)
}

/// Whether the confirm button renders disabled. **Display only** — see the
/// module doc; `order::state::begin_submit` is the guard.
pub fn confirm_disabled(phase: &TicketPhase) -> bool {
    match phase {
        TicketPhase::Reviewing(_) => false,
        TicketPhase::Settled { outcome, .. } => !outcome.is_same_id_retryable(),
        _ => true,
    }
}

/// The confirm button's label. A retry after an ambiguous failure says so
/// *and* says the same id is reused — otherwise an operator has no way to know
/// why retrying after a 502 is safe.
pub fn confirm_label(phase: &TicketPhase) -> &'static str {
    match phase {
        TicketPhase::Submitting(_) => "Placing…",
        TicketPhase::Settled { outcome, .. } if outcome.is_same_id_retryable() => {
            "Retry with the same order id"
        }
        _ => "Place order",
    }
}

/// Headline and container classes for an outcome.
///
/// Two rules encoded here. A **duplicate is styled as a success**: it means the
/// idempotency key fired and no second order was placed. And an **ambiguous
/// failure says "may"**: `submit_order` returns 502 on any `place_order` error
/// including a timeout where the order did reach Alpaca, so "failed" on its own
/// would be a lie an operator acts on.
pub fn outcome_headline(outcome: &SubmitOutcome) -> (&'static str, &'static str) {
    const OK: &str = "bg-emerald-50 text-emerald-900";
    const BAD: &str = "bg-red-50 text-red-900";
    const WARN: &str = "bg-amber-50 text-amber-900";
    match outcome {
        SubmitOutcome::Placed { .. } => ("Order placed.", OK),
        SubmitOutcome::Duplicate { .. } => ("Already submitted — no second order was placed.", OK),
        SubmitOutcome::Rejected { .. } => ("Rejected by the risk engine.", BAD),
        SubmitOutcome::BadClientOrderId { .. } => (
            "This browser produced a malformed order id. Do not place orders \
             from this page until it is fixed.",
            BAD,
        ),
        SubmitOutcome::SessionExpired => ("Session expired. Sign in again.", WARN),
        SubmitOutcome::Forbidden => (
            "Refused. The session could not be verified for a mutating request.",
            BAD,
        ),
        SubmitOutcome::Unavailable => (
            "Trading is disarmed on this deployment; no order was placed.",
            WARN,
        ),
        SubmitOutcome::Refused { .. } => ("Refused by the server; no order was placed.", BAD),
        SubmitOutcome::Failed { .. } => (
            "Submission failed. The order MAY still have reached the broker — \
             check the blotter below before retrying.",
            WARN,
        ),
        SubmitOutcome::Unreachable => (
            "Could not reach the server. The order MAY have been placed — \
             check the blotter below before retrying.",
            WARN,
        ),
    }
}

/// A short, non-identifying detail line, or `None`. Carries a **code**, never
/// core-api's internal error text — that envelope embeds hosts, DSN fragments
/// and vendor URLs. The one exception is a duplicate's `prior_status`, which is
/// a plain status word the operator must see: "already submitted" and "already
/// submitted, prior status rejected" are very different facts.
pub fn outcome_detail(outcome: &SubmitOutcome) -> Option<String> {
    match outcome {
        SubmitOutcome::Refused { code } | SubmitOutcome::Failed { code } => Some(code.clone()),
        SubmitOutcome::Duplicate { prior_status, .. } => Some(prior_status.clone()),
        _ => None,
    }
}

/// The line shown when no CSRF token is available.
///
/// Deliberately does **not** say submission is disabled, because it is not —
/// see `api::csrf_header_value` and the plan's settled decision 5. With
/// `AUTH_ENABLED=false` there is no token to have, and core-api requires none.
/// A `None` token can also mean "still loading" (the SSR future has not
/// resolved yet), which is why the caller must never hard-disable the confirm
/// control on this warning alone — see [`crate::csrf::use_csrf_token`]'s doc.
pub fn csrf_warning(csrf_available: bool) -> Option<&'static str> {
    if csrf_available {
        None
    } else {
        Some(
            "No CSRF token is available for this page. If this deployment \
             requires one, the server will refuse the order and say so; it is \
             expected when authentication is turned off.",
        )
    }
}

/// A stable key for a violation row. Violations have no id and never reorder,
/// but keying on an index is banned outright on this screen, and two
/// violations can legitimately share a code (two `missing_price` on one
/// stop-limit), so the key is code + message.
pub fn violation_key(v: &Violation) -> String {
    format!("{}:{}", v.code, v.message)
}

/// The order ticket.
///
/// `phase` comes down read-only; every transition is requested upward. The
/// parent is `crate::screens::trading`, which owns the phase signal, runs the
/// synchronous double-submit guard in `on_confirm`, and makes the network call.
/// `on_confirm` deliberately carries **no payload**: the request that is sent
/// is the snapshot stored in the phase, never anything re-read from this
/// component's live draft.
#[component]
pub fn OrderTicket(
    phase: ReadSignal<TicketPhase>,
    csrf_available: bool,
    on_review: EventHandler<OrderDraft>,
    on_back_to_edit: EventHandler<()>,
    on_confirm: EventHandler<()>,
    on_dismiss: EventHandler<()>,
) -> Element {
    // Parsed once from the registry embedded in `crates/contracts`; no I/O,
    // but still a full serde_yaml parse -- use_hook memoizes it for the life
    // of this component so it does not re-run on every keystroke's re-render.
    let choices = use_hook(instrument_choices);
    let first = choices
        .first()
        .map(|c| c.id.clone())
        .unwrap_or_else(|| "AAPL.US".to_string());
    let mut draft = use_signal(move || OrderDraft::blank(&first));

    let phase_now = phase();
    let frozen = inputs_disabled(&phase_now);
    let issues = validate_draft(&draft(), &choices);
    let can_review = matches!(phase_now, TicketPhase::Editing) && issues.is_empty();
    let order_type = draft().order_type.clone();
    let wants_limit = matches!(order_type.as_str(), "limit" | "stop_limit");
    let wants_stop = matches!(order_type.as_str(), "stop" | "stop_limit");

    rsx! {
        // A div, never a form: see the module doc.
        div { class: "rounded-md bg-white p-4 shadow-sm",
            h2 { class: "mb-3 text-sm font-semibold text-slate-600", "Order ticket" }

            if let Some(warning) = csrf_warning(csrf_available) {
                p { class: "mb-3 rounded bg-amber-50 p-2 text-xs text-amber-900", role: "status",
                    "{warning}"
                }
            }

            div { class: "grid grid-cols-2 gap-3 sm:grid-cols-3",
                label { class: "text-xs font-medium text-slate-700",
                    "Instrument"
                    select {
                        class: "mt-1 block w-full rounded-md border border-slate-300 px-2 py-1 text-sm",
                        disabled: frozen,
                        value: "{draft().instrument_id}",
                        onchange: move |e| draft.write().instrument_id = e.value(),
                        for choice in choices.iter() {
                            option { key: "{choice.id}", value: "{choice.id}", "{choice.id}" }
                        }
                    }
                }
                label { class: "text-xs font-medium text-slate-700",
                    "Side"
                    select {
                        class: "mt-1 block w-full rounded-md border border-slate-300 px-2 py-1 text-sm",
                        disabled: frozen,
                        value: "{draft().side}",
                        onchange: move |e| draft.write().side = e.value(),
                        for s in SIDES.iter() {
                            option { key: "{s}", value: "{s}", "{s}" }
                        }
                    }
                }
                label { class: "text-xs font-medium text-slate-700",
                    "Order type"
                    select {
                        class: "mt-1 block w-full rounded-md border border-slate-300 px-2 py-1 text-sm",
                        disabled: frozen,
                        value: "{draft().order_type}",
                        onchange: move |e| draft.write().order_type = e.value(),
                        for t in ORDER_TYPES.iter() {
                            option { key: "{t}", value: "{t}", "{t}" }
                        }
                    }
                }
                label { class: "text-xs font-medium text-slate-700",
                    "Size is"
                    select {
                        class: "mt-1 block w-full rounded-md border border-slate-300 px-2 py-1 text-sm",
                        disabled: frozen,
                        value: match draft().size_mode { SizeMode::Qty => "qty", SizeMode::Notional => "notional" },
                        onchange: move |e| {
                            draft.write().size_mode = if e.value() == "notional" {
                                SizeMode::Notional
                            } else {
                                SizeMode::Qty
                            };
                        },
                        option { key: "qty", value: "qty", "quantity" }
                        option { key: "notional", value: "notional", "notional ($)" }
                    }
                }
                label { class: "text-xs font-medium text-slate-700",
                    "Size"
                    input {
                        r#type: "text",
                        inputmode: "decimal",
                        class: "mt-1 block w-full rounded-md border border-slate-300 px-2 py-1 font-mono text-sm",
                        disabled: frozen,
                        value: "{draft().size}",
                        oninput: move |e| draft.write().size = e.value(),
                    }
                }
                label { class: "text-xs font-medium text-slate-700",
                    "Time in force"
                    select {
                        class: "mt-1 block w-full rounded-md border border-slate-300 px-2 py-1 text-sm",
                        disabled: frozen,
                        value: "{draft().requested_tif}",
                        onchange: move |e| draft.write().requested_tif = e.value(),
                        for t in TIME_IN_FORCES.iter() {
                            option { key: "{t}", value: "{t}", "{t}" }
                        }
                    }
                }
                if wants_limit {
                    label { class: "text-xs font-medium text-slate-700",
                        "Limit price"
                        input {
                            r#type: "text",
                            inputmode: "decimal",
                            class: "mt-1 block w-full rounded-md border border-slate-300 px-2 py-1 font-mono text-sm",
                            disabled: frozen,
                            value: "{draft().limit_price}",
                            oninput: move |e| draft.write().limit_price = e.value(),
                        }
                    }
                }
                if wants_stop {
                    label { class: "text-xs font-medium text-slate-700",
                        "Stop price"
                        input {
                            r#type: "text",
                            inputmode: "decimal",
                            class: "mt-1 block w-full rounded-md border border-slate-300 px-2 py-1 font-mono text-sm",
                            disabled: frozen,
                            value: "{draft().stop_price}",
                            oninput: move |e| draft.write().stop_price = e.value(),
                        }
                    }
                }
            }

            label { class: "mt-3 flex items-center gap-2 text-xs font-medium text-slate-700",
                input {
                    r#type: "checkbox",
                    disabled: frozen,
                    checked: draft().bracket,
                    onchange: move |e| draft.write().bracket = e.checked(),
                }
                "Bracket (broker-held take-profit and stop-loss)"
            }

            if draft().bracket {
                div { class: "mt-2 grid grid-cols-2 gap-3 sm:grid-cols-3",
                    label { class: "text-xs font-medium text-slate-700",
                        "Take-profit limit"
                        input {
                            r#type: "text",
                            inputmode: "decimal",
                            class: "mt-1 block w-full rounded-md border border-slate-300 px-2 py-1 font-mono text-sm",
                            disabled: frozen,
                            value: "{draft().take_profit_price}",
                            oninput: move |e| draft.write().take_profit_price = e.value(),
                        }
                    }
                    label { class: "text-xs font-medium text-slate-700",
                        "Stop-loss stop"
                        input {
                            r#type: "text",
                            inputmode: "decimal",
                            class: "mt-1 block w-full rounded-md border border-slate-300 px-2 py-1 font-mono text-sm",
                            disabled: frozen,
                            value: "{draft().stop_loss_price}",
                            oninput: move |e| draft.write().stop_loss_price = e.value(),
                        }
                    }
                    label { class: "text-xs font-medium text-slate-700",
                        "Stop-loss limit (optional)"
                        input {
                            r#type: "text",
                            inputmode: "decimal",
                            class: "mt-1 block w-full rounded-md border border-slate-300 px-2 py-1 font-mono text-sm",
                            disabled: frozen,
                            value: "{draft().stop_loss_limit_price}",
                            oninput: move |e| draft.write().stop_loss_limit_price = e.value(),
                        }
                    }
                }
                p { class: "mt-1 text-xs text-slate-500",
                    "Leave the stop-loss limit empty for a plain stop. That is a \
                     valid exit and is sent as an absent field, never as a null."
                }
            }

            if !issues.is_empty() && !frozen {
                ul { class: "mt-3 space-y-1",
                    for i in issues.iter() {
                        li { key: "{i.field}:{i.message}", class: "text-xs text-amber-800",
                            // A text node, never dangerous_inner_html.
                            "{i.message}"
                        }
                    }
                }
            }

            div { class: "mt-4 flex gap-2",
                button {
                    // Never type="submit": Enter twice in a text field must not
                    // be able to place a live order.
                    r#type: "button",
                    disabled: !can_review,
                    class: "rounded-md bg-amber-100 px-3 py-1.5 text-sm font-semibold text-slate-700 hover:bg-amber-200 disabled:opacity-50",
                    onclick: move |_| on_review.call(draft()),
                    "Review order"
                }
            }

            if let Some(reviewed) = reviewed_of(&phase_now) {
                ReviewPanel {
                    reviewed: reviewed.clone(),
                    phase: phase_now.clone(),
                    on_back_to_edit,
                    on_confirm,
                }
            }

            if let TicketPhase::Settled { outcome, .. } = &phase_now {
                OutcomePanel { outcome: outcome.clone(), on_dismiss }
            }
        }
    }
}

/// The reviewed snapshot, if the phase has one.
fn reviewed_of(phase: &TicketPhase) -> Option<&ReviewedOrder> {
    match phase {
        TicketPhase::Reviewing(r) | TicketPhase::Submitting(r) => Some(r),
        TicketPhase::Settled { reviewed, .. } => Some(reviewed),
        TicketPhase::Editing => None,
    }
}

/// What will actually be sent, plus the numbers recomputed from it. An inline
/// expanding panel, never an overlay modal — Dioxus 0.7.9 has no focus trap.
#[component]
fn ReviewPanel(
    reviewed: ReviewedOrder,
    phase: TicketPhase,
    on_back_to_edit: EventHandler<()>,
    on_confirm: EventHandler<()>,
) -> Element {
    let r = &reviewed.request;
    rsx! {
        div { class: "mt-4 rounded-md border border-slate-300 bg-slate-50 p-3",
            h3 { class: "mb-2 text-sm font-semibold text-slate-700",
                "This is exactly what will be sent"
            }
            dl { class: "grid grid-cols-2 gap-x-4 gap-y-1 text-xs sm:grid-cols-3",
                dt { class: "text-slate-500", "Instrument" }
                dd { class: "font-mono", "{r.instrument_id}" }
                dt { class: "text-slate-500", "Side / type" }
                dd { class: "font-mono", "{r.side} {r.order_type}" }
                dt { class: "text-slate-500", "Quantity" }
                dd { class: "font-mono", "{r.qty.clone().unwrap_or_else(|| String::from(\"—\"))}" }
                dt { class: "text-slate-500", "Notional" }
                dd { class: "font-mono", "{r.notional.clone().unwrap_or_else(|| String::from(\"—\"))}" }
                dt { class: "text-slate-500", "Limit / stop" }
                dd { class: "font-mono",
                    "{r.limit_price.clone().unwrap_or_else(|| String::from(\"—\"))} / {r.stop_price.clone().unwrap_or_else(|| String::from(\"—\"))}"
                }
                dt { class: "text-slate-500", "Time in force" }
                dd { class: "font-mono font-semibold", "{r.time_in_force}" }
                dt { class: "text-slate-500", "Order class" }
                dd { class: "font-mono",
                    if r.order_class.is_empty() { "simple" } else { "{r.order_class}" }
                }
                dt { class: "text-slate-500", "Order id" }
                dd { class: "font-mono text-slate-500", "{r.client_order_id}" }
            }

            if let Some(note) = tif_note(&reviewed.tif) {
                p { class: "mt-2 rounded bg-amber-50 p-2 text-xs text-amber-900", role: "status",
                    "{note}"
                }
            }

            if let Some(tp) = r.take_profit.as_ref() {
                p { class: "mt-2 text-xs text-slate-600",
                    "Take-profit limit {tp.limit_price}"
                }
            }
            if let Some(sl) = r.stop_loss.as_ref() {
                p { class: "text-xs text-slate-600",
                    "Stop-loss stop {sl.stop_price}"
                    if let Some(lp) = sl.limit_price.as_ref() {
                        ", limit {lp}"
                    } else {
                        " (plain stop)"
                    }
                }
            }

            if let Some(g) = reviewed.geometry.as_ref() {
                div { class: "mt-2 rounded bg-white p-2 text-xs",
                    p { class: "mb-1 font-semibold text-slate-600",
                        "Recomputed from the prices above — not copied from the form"
                    }
                    p { class: "font-mono",
                        "risk/unit {g.risk_per_unit} · reward/unit {g.reward_per_unit}"
                    }
                    p { class: "font-mono",
                        if let Some(rr) = g.risk_reward {
                            "R:R {rr}"
                        } else {
                            "R:R — (stop is at or through the entry price)"
                        }
                    }
                    if let Some(loss) = reviewed.max_loss {
                        p { class: "font-mono", "worst case at the stop {loss}" }
                    }
                    if let Some(n) = reviewed.estimated_notional {
                        p { class: "font-mono text-slate-500",
                            "estimated notional {n} (the server uses a live quote and may differ)"
                        }
                    }
                    if let Some(w) = geometry_warning(g) {
                        p { class: "mt-1 rounded bg-red-50 p-1 text-red-800", role: "status", "{w}" }
                    }
                }
            }

            div { class: "mt-3 flex gap-2",
                button {
                    r#type: "button",
                    disabled: matches!(phase, TicketPhase::Submitting(_)),
                    class: "rounded-md border border-slate-300 px-3 py-1.5 text-sm text-slate-700 hover:bg-slate-100 disabled:opacity-50",
                    onclick: move |_| on_back_to_edit.call(()),
                    "Back to edit"
                }
                button {
                    // Never type="submit".
                    r#type: "button",
                    disabled: confirm_disabled(&phase),
                    class: "rounded-md bg-emerald-600 px-3 py-1.5 text-sm font-semibold text-white hover:bg-emerald-700 disabled:opacity-50",
                    onclick: move |_| on_confirm.call(()),
                    "{confirm_label(&phase)}"
                }
            }
        }
    }
}

/// The resolved outcome. Never auto-dismisses: it clears only when the
/// operator presses the button.
#[component]
fn OutcomePanel(outcome: SubmitOutcome, on_dismiss: EventHandler<()>) -> Element {
    let (title, class) = outcome_headline(&outcome);
    rsx! {
        div { class: "mt-4 rounded-md p-3 text-sm {class}", role: "status",
            p { class: "font-semibold", "{title}" }
            if let Some(detail) = outcome_detail(&outcome) {
                p { class: "mt-1 font-mono text-xs", "{detail}" }
            }
            match &outcome {
                SubmitOutcome::Placed { client_order_id, broker_order_id } => rsx! {
                    p { class: "mt-1 font-mono text-xs",
                        "order id {client_order_id} · broker {broker_order_id}"
                    }
                },
                SubmitOutcome::Duplicate { client_order_id, .. } => rsx! {
                    p { class: "mt-1 font-mono text-xs", "order id {client_order_id}" }
                },
                SubmitOutcome::Rejected { violations, .. } => rsx! {
                    ul { class: "mt-2 space-y-1",
                        // EVERY violation. The risk engine is not fail-fast and
                        // a 422 routinely carries several.
                        for v in violations.iter() {
                            li { key: "{violation_key(v)}", class: "text-xs",
                                span { class: "font-mono font-semibold", "{v.code}" }
                                " — "
                                // A text node, never dangerous_inner_html.
                                "{v.message}"
                            }
                        }
                    }
                },
                SubmitOutcome::BadClientOrderId { message } => rsx! {
                    p { class: "mt-1 text-xs", "{message}" }
                },
                _ => rsx! {},
            }
            button {
                r#type: "button",
                class: "mt-3 rounded-md border border-current px-3 py-1 text-xs font-semibold",
                onclick: move |_| on_dismiss.call(()),
                "Start a new order"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::order::request::OrderRequest;
    use contracts::registry::AssetClass;
    use rust_decimal::Decimal;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).expect("a decimal")
    }

    fn reviewed() -> ReviewedOrder {
        ReviewedOrder {
            request: OrderRequest {
                instrument_id: "BTC-USD.X".into(),
                side: "buy".into(),
                order_type: "market".into(),
                order_class: String::new(),
                qty: Some("0.001".into()),
                notional: None,
                limit_price: None,
                stop_price: None,
                take_profit: None,
                stop_loss: None,
                time_in_force: "gtc".into(),
                client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
            },
            tif: DerivedTif {
                effective: "gtc".into(),
                coerced_from: Some("day".into()),
            },
            asset_class: AssetClass::Crypto,
            geometry: None,
            estimated_notional: None,
            max_loss: None,
        }
    }

    #[test]
    fn a_coerced_time_in_force_is_called_out_by_name() {
        // Spec finding I4. The panel must not merely show "gtc" -- it has to
        // say the operator asked for something else and did not get it.
        let note = tif_note(&DerivedTif {
            effective: "gtc".into(),
            coerced_from: Some("day".into()),
        })
        .expect("a note");
        assert!(note.contains("gtc"), "{note}");
        assert!(note.contains("day"), "{note}");
        assert!(note.to_lowercase().contains("crypto"), "{note}");
    }

    #[test]
    fn an_uncoerced_time_in_force_gets_no_note() {
        assert_eq!(
            tif_note(&DerivedTif {
                effective: "day".into(),
                coerced_from: None,
            }),
            None
        );
    }

    #[test]
    fn inverted_geometry_is_warned_about_and_sane_geometry_is_not() {
        let sane = RecomputedGeometry {
            risk_per_unit: d("5"),
            reward_per_unit: d("10"),
            risk_reward: Some(d("2")),
            inverted: false,
            entry_outside_bracket: false,
        };
        let inverted = RecomputedGeometry {
            inverted: true,
            ..sane.clone()
        };
        assert_eq!(geometry_warning(&sane), None);
        assert!(geometry_warning(&inverted).is_some());
    }

    #[test]
    fn inputs_are_live_only_while_editing() {
        // The reviewed order is a snapshot by value; letting the form stay
        // editable behind it would let an operator confirm something they
        // never read.
        assert!(!inputs_disabled(&TicketPhase::Editing));
        assert!(inputs_disabled(&TicketPhase::Reviewing(reviewed())));
        assert!(inputs_disabled(&TicketPhase::Submitting(reviewed())));
        assert!(inputs_disabled(&TicketPhase::Settled {
            reviewed: reviewed(),
            outcome: SubmitOutcome::Unreachable,
        }));
    }

    #[test]
    fn the_confirm_button_is_disabled_whenever_a_submission_is_in_flight() {
        // Belt to the guard's braces. `disabled:` alone is NOT the guard --
        // it only takes effect after a re-render -- so this is display, and
        // order::state::begin_submit is correctness.
        assert!(!confirm_disabled(&TicketPhase::Reviewing(reviewed())));
        assert!(confirm_disabled(&TicketPhase::Submitting(reviewed())));
        assert!(confirm_disabled(&TicketPhase::Editing));
        assert_eq!(
            confirm_label(&TicketPhase::Submitting(reviewed())),
            "Placing…"
        );
        assert_eq!(
            confirm_label(&TicketPhase::Reviewing(reviewed())),
            "Place order"
        );
    }

    #[test]
    fn a_retryable_settled_phase_re_enables_confirm_with_a_retry_label() {
        // The one sanctioned id reuse: a byte-identical resend after an
        // ambiguous failure. The label must say the key is reused, or an
        // operator will not understand why a "retry" is safe after a 502.
        let phase = TicketPhase::Settled {
            reviewed: reviewed(),
            outcome: SubmitOutcome::Failed {
                code: "bad_gateway".into(),
            },
        };
        assert!(!confirm_disabled(&phase));
        assert!(confirm_label(&phase).to_lowercase().contains("retry"));
    }

    #[test]
    fn a_duplicate_reads_as_success_not_as_an_error() {
        // 200 {"duplicate": true} means the idempotency key worked and NO
        // second order was placed. Styling it as a failure would teach the
        // operator to retry, which is the exact behavior the key exists to
        // make unnecessary.
        let (placed_title, placed_class) = outcome_headline(&SubmitOutcome::Placed {
            client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
            broker_order_id: "b-1".into(),
        });
        let (dup_title, dup_class) = outcome_headline(&SubmitOutcome::Duplicate {
            client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
            prior_status: "submitted".into(),
            broker_order_id: Some("b-1".into()),
        });
        assert_eq!(
            dup_class, placed_class,
            "a duplicate is styled as a success"
        );
        assert_ne!(dup_title, placed_title, "but it says something different");
        let (_, rejected_class) = outcome_headline(&SubmitOutcome::Rejected {
            client_order_id: None,
            violations: vec![],
        });
        assert_ne!(dup_class, rejected_class);
    }

    #[test]
    fn an_ambiguous_failure_says_the_order_may_have_reached_the_broker() {
        // submit_order marks the submission failed and returns 502 on ANY
        // place_order error, including a timeout where the order DID reach
        // Alpaca. "Failed" on its own would be a lie an operator acts on.
        for outcome in [
            SubmitOutcome::Failed {
                code: "bad_gateway".into(),
            },
            SubmitOutcome::Unreachable,
        ] {
            let (title, _) = outcome_headline(&outcome);
            assert!(
                title.to_lowercase().contains("may"),
                "must not claim the order definitely did not happen: {title}"
            );
        }
    }

    #[test]
    fn outcome_detail_carries_a_code_and_never_an_internal_message() {
        assert_eq!(
            outcome_detail(&SubmitOutcome::Refused {
                code: "bad_request".into()
            })
            .as_deref(),
            Some("bad_request")
        );
        assert_eq!(
            outcome_detail(&SubmitOutcome::Failed {
                code: "bad_gateway".into()
            })
            .as_deref(),
            Some("bad_gateway")
        );
        // A duplicate's detail is the PRIOR submission's status, which the
        // operator has to see: "already submitted" plus "prior status:
        // rejected" is a very different fact from "already submitted".
        assert_eq!(
            outcome_detail(&SubmitOutcome::Duplicate {
                client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
                prior_status: "rejected".into(),
                broker_order_id: None,
            })
            .as_deref(),
            Some("rejected")
        );
        assert_eq!(outcome_detail(&SubmitOutcome::SessionExpired), None);
    }

    #[test]
    fn a_missing_csrf_token_warns_but_never_reads_as_a_blocked_submission() {
        assert_eq!(csrf_warning(true), None);
        let w = csrf_warning(false).expect("a warning");
        assert!(!w.to_lowercase().contains("disabled"), "{w}");
    }

    #[test]
    fn violations_key_on_their_content_never_on_a_row_index() {
        let a = Violation {
            code: "missing_price".into(),
            message: "limit order requires limit_price".into(),
        };
        let b = Violation {
            code: "missing_price".into(),
            message: "stop_limit requires stop_price".into(),
        };
        assert_ne!(violation_key(&a), violation_key(&b));
        assert_eq!(violation_key(&a), violation_key(&a.clone()));
    }
}
