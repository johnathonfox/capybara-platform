//! **The banner for close orders whose fate was never established** — B4-BL4.
//!
//! # The gap this closes
//!
//! Every warning about an ambiguous close used to be rendered *inside the
//! matching table row*: the settled outcome, the "may or may not have reached
//! the broker" copy, and the Retry control were all filtered to a row in
//! `crate::components::positions_panel`. So when the position stopped
//! appearing in the merged rows, all three vanished with it.
//!
//! **That happens precisely when the close probably succeeded.** A close that
//! actually reached the broker is exactly what removes the row — which means
//! the operator lost the warning at the moment it mattered most, and the key
//! was stranded: still outstanding, still carried into any future arm, and
//! with nothing on screen saying so.
//!
//! This banner is therefore rendered from `crate::trading::live_keys::LiveKeys`
//! directly, **not** from the rows. It has no dependency on the positions
//! table at all, which is the whole point: a fact about the broker should not
//! be displayed only while a fact about the ledger happens to agree with it.
//!
//! # It is also what makes persistence safe
//!
//! `live_keys` uses `localStorage`, so an outstanding key now survives a
//! reload and reaches a second tab. That is the fix for B4-BL2, and it adds a
//! hazard the transient version did not have: a key that is *stale* rather
//! than genuinely outstanding would make the next close of that instrument
//! dedup against the old one and place nothing.
//!
//! Two things answer that, and this component is both of them — the key is
//! always visible while it exists, and [`UnresolvedKeys`]'s control is the one
//! way to resolve one without an answer from the far side
//! (`crate::trading::action::resolve_key`). The copy names what the operator
//! must check first, because pressing it is a claim about the broker, not a
//! dismissal of a notification.

use dioxus::prelude::*;

use crate::components::unconfirmed_submissions::SubmissionsFetch;
use crate::trading::action::{ActionState, RowAction};
use crate::trading::live_keys::LiveKey;

/// What core-api recorded for one key (gap #11), or `None` when the read has
/// not answered for it. Says what the record proves and nothing more.
pub(crate) fn key_note(
    client_order_id: &str,
    server: &crate::api::SubmissionList,
) -> Option<String> {
    if let Some(s) = server
        .submissions
        .iter()
        .find(|s| s.client_order_id == client_order_id)
    {
        // The OMS ledger outranks any mark: the broker feed recorded it.
        if let Some(st) = &s.oms_status {
            return Some(format!(
                "core-api: the broker feed recorded this order ({st}); it was placed."
            ));
        }
        return Some(match (s.status.as_str(), s.evidence.as_deref()) {
            ("pending", _) if !s.settled => "core-api: still being sent.".to_string(),
            ("pending", _) => {
                "core-api: unconfirmed. Ask the broker above before clearing.".to_string()
            }
            ("submitted", _) => match &s.broker_order_id {
                Some(b) => format!(
                    "core-api recorded this as placed (broker id {b}); the blotter shows its fate."
                ),
                None => "core-api recorded this as placed; the blotter shows its fate.".to_string(),
            },
            ("rejected", _) => "core-api: refused by risk; nothing was placed.".to_string(),
            ("failed", Some("broker_absent")) => {
                "core-api: at submit time the broker had no order under this id. Ask the broker above."
                    .to_string()
            }
            ("failed", Some("reconcile_absent")) => {
                "core-api: reconciliation did not find it at the broker. Ask the broker above."
                    .to_string()
            }
            ("failed", _) => "core-api: failed.".to_string(),
            (other, _) => format!("core-api status: {other}."),
        });
    }
    server
        .missing_ids
        .as_ref()
        .is_some_and(|m| m.iter().any(|id| id == client_order_id))
        .then(|| "core-api has no record of this id.".to_string())
}

/// What this key means, in the operator's terms. Pure so the copy is
/// unit-tested rather than read off a rendered page.
///
/// Deliberately says **may** in both directions. The browser genuinely does
/// not know: the send came back without an answer, so "it was placed" and "it
/// was not placed" are both live possibilities, and any copy that picks one is
/// lying. The instruction is therefore to go and look, not to retry or to wait.
pub(crate) fn unresolved_summary(key: &LiveKey) -> String {
    let what = match key.action {
        RowAction::Close => "close",
        // Not reachable today: `CancelOrders` mints no key and `LiveKeys`
        // refuses to record an empty one, so no cancel can ever appear here.
        // Matched rather than assumed so that giving it a key later cannot
        // silently produce copy that calls a cancel a close.
        RowAction::CancelOrders => "cancel",
    };
    format!(
        "A {what} of {} ({}) was sent and never answered. It may or may not \
         have reached the broker.",
        key.instrument_id, key.ledger_qty
    )
}

/// The label on the control that drops a key without an answer.
///
/// Names the **check**, not its result. An earlier draft read "I checked the
/// blotter — no such order", which the live run of 2026-08-02 showed to be
/// wrong in half the cases it exists for: an operator who checks the blotter
/// and *finds* the order has resolved the ambiguity just as completely as one
/// who does not, and would have had no honest button to press. Both answers
/// end the uncertainty; only the looking matters.
///
/// "Dismiss" would be wrong in the other direction — it reads as clearing a
/// notification, when what it actually does is retire the one thing standing
/// between a second close and a duplicate order.
pub(crate) const RESOLVE_LABEL: &str = "I checked the blotter — clear this";

/// Renders nothing when no key is outstanding, and a warning banner listing
/// every outstanding key when one is.
///
/// Not gated on `can_act`, unlike every control in the positions panel: this
/// is a *statement of fact* about orders that were already sent, and an
/// operator whose deployment has since been disarmed still needs to read it.
/// The resolve control inside it mutates only this browser's store — it sends
/// nothing to core-api and reaches no broker — so gating it on trading being
/// armed would hide the only exit from a stale key for no safety gain.
#[component]
pub fn UnresolvedKeys(
    action: ReadSignal<ActionState>,
    /// core-api's record of these keys (`?ids=`), gap #11.
    server: ReadSignal<SubmissionsFetch>,
    on_resolve: EventHandler<(String, RowAction)>,
) -> Element {
    let state = action();
    if state.keys.is_empty() {
        return rsx! {};
    }
    let server = server();
    let server_failed = matches!(server, Some(Err(())));
    // Refused while a call is in flight (`action::resolve_key`), so the control
    // must not look live either.
    let in_flight = state.is_in_flight();
    rsx! {
        div {
            class: "mb-4 rounded-md border border-amber-300 bg-amber-50 p-3 text-sm text-amber-900",
            role: "alert",
            div { class: "flex flex-wrap items-baseline gap-x-3",
                p { class: "font-semibold", "Unresolved orders — check the orders blotter below" }
                span { class: crate::components::ui::MICRO_LABEL, "This browser" }
            }
            ul { class: "mt-2 space-y-2",
                for key in state.keys.iter() {
                    li {
                        key: "{key.instrument_id}-{key.client_order_id}",
                        class: "flex flex-wrap items-center gap-x-3 gap-y-1",
                        span { "{unresolved_summary(key)}" }
                        span { class: "font-mono text-xs text-amber-800", "{key.client_order_id}" }
                        if let Some(Ok(list)) = &server {
                            if let Some(note) = key_note(&key.client_order_id, list) {
                                span { class: "text-xs font-medium", "{note}" }
                            }
                        }
                        button {
                            class: "rounded-md border border-amber-400 px-2 py-1 text-xs font-semibold text-amber-900 disabled:opacity-50",
                            disabled: in_flight,
                            onclick: {
                                let instrument_id = key.instrument_id.clone();
                                let row_action = key.action;
                                move |_| on_resolve.call((instrument_id.clone(), row_action))
                            },
                            "{RESOLVE_LABEL}"
                        }
                    }
                }
            }
            if server_failed {
                p { class: "mt-2 text-xs", "Could not check these with core-api." }
            }
            p { class: "mt-2 text-xs",
                "While an entry is listed, closing this instrument again reuses \
                 its order id. Clear an entry once you know whether that order \
                 exists — either answer ends the uncertainty."
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close_key() -> LiveKey {
        LiveKey {
            instrument_id: "BTC-USD.X".into(),
            action: RowAction::Close,
            client_order_id: "capy-1".into(),
            ledger_qty: "0.5".into(),
        }
    }

    #[test]
    fn the_summary_names_the_instrument_the_quantity_and_the_uncertainty() {
        let s = unresolved_summary(&close_key());
        assert!(s.contains("BTC-USD.X"), "{s}");
        assert!(s.contains("0.5"), "{s}");
        assert!(s.contains("close"), "{s}");
    }

    #[test]
    fn the_summary_never_claims_the_order_did_or_did_not_reach_the_broker() {
        // The browser does not know. Copy that picks a side is a false claim
        // either way, and the operator's next action (go and look) depends on
        // being told that plainly -- the same rule B4-BL6 established for the
        // ledger cell: "we could not establish it" is not "it is false".
        let s = unresolved_summary(&close_key()).to_lowercase();
        assert!(
            s.contains("may or may not"),
            "the uncertainty must be stated outright: {s}"
        );
        assert!(!s.contains("was placed"), "{s}");
        assert!(!s.contains("was not placed"), "{s}");
        assert!(!s.contains("failed"), "{s}");
    }

    #[test]
    fn the_resolve_label_states_the_claim_rather_than_offering_a_dismissal() {
        // This control retires the one thing standing between the operator's
        // next Close and a duplicate live order. A label like "Dismiss" would
        // read as clearing a notification.
        let l = RESOLVE_LABEL.to_lowercase();
        assert!(l.contains("blotter"), "{RESOLVE_LABEL}");
        assert!(!l.contains("dismiss"), "{RESOLVE_LABEL}");
    }

    #[test]
    fn the_resolve_label_names_the_check_and_not_its_result() {
        // Found live, 2026-08-02. The label read "no such order", which fits
        // only ONE of the two ways the check ends. An operator who looks and
        // FINDS the order has resolved the ambiguity too -- and under that
        // wording had no honest control to press, so the key would sit
        // outstanding forever and every later close of that instrument would
        // dedup into a no-op.
        let l = RESOLVE_LABEL.to_lowercase();
        assert!(
            !l.contains("no such order"),
            "the label must not presuppose what the blotter showed: {RESOLVE_LABEL}"
        );
    }

    // ---- T-BL1: rendered ------------------------------------------------

    #[derive(Props, Clone, PartialEq)]
    struct HarnessProps {
        action: ActionState,
        server: SubmissionsFetch,
    }

    #[allow(non_snake_case)]
    fn Harness(props: HarnessProps) -> Element {
        let action = use_signal(|| props.action.clone());
        let server = use_signal(|| props.server.clone());
        rsx! {
            UnresolvedKeys {
                action: ReadSignal::from(action),
                server: ReadSignal::from(server),
                on_resolve: move |_| {},
            }
        }
    }

    fn html(action: ActionState) -> String {
        crate::testing::render(
            Harness,
            HarnessProps {
                action,
                server: None,
            },
        )
    }

    fn html_with(action: ActionState, server: SubmissionsFetch) -> String {
        crate::testing::render(Harness, HarnessProps { action, server })
    }

    const K: &str = "capy-6f1c2b9e-1d2a-4c3b-9e8f-0a1b2c3d4e5f";

    fn row(status: &str, settled: bool, evidence: Option<&str>) -> crate::api::SubmissionView {
        crate::api::SubmissionView {
            client_order_id: K.into(),
            instrument_id: "BTC-USD.X".into(),
            side: "SELL".into(),
            status: status.into(),
            http_status: None,
            broker_order_id: Some("b-9".into()),
            order_type: None,
            qty: Some("0.5".into()),
            notional: None,
            limit_price: None,
            stop_price: None,
            origin: "MANUAL".into(),
            strategy_id: None,
            strategy_version: None,
            idea_id: None,
            age_ms: 1,
            updated_ns: 1,
            settled,
            oms_status: None,
            oms_filled_qty: None,
            evidence: evidence.map(str::to_string),
        }
    }

    fn one(r: crate::api::SubmissionView) -> crate::api::SubmissionList {
        crate::api::SubmissionList {
            total: 1,
            settle_ms: 240_000,
            submissions: vec![r],
            missing_ids: Some(vec![]),
        }
    }

    #[test]
    fn every_record_gets_its_own_note() {
        let note = |r| key_note(K, &one(r)).unwrap();
        assert!(note(row("pending", false, None)).contains("still being sent"));
        assert!(note(row("pending", true, None)).contains("Ask the broker above"));
        assert!(note(row("submitted", true, None)).contains("broker id b-9"));
        assert!(note(row("rejected", true, None)).contains("nothing was placed"));
        assert!(note(row("failed", true, Some("broker_absent"))).contains("at submit time"));
        let recorded = crate::api::SubmissionView {
            oms_status: Some("FILLED".into()),
            ..row("failed", true, Some("broker_absent"))
        };
        assert!(note(recorded).contains("it was placed"));
        assert!(note(row("failed", true, Some("reconcile_absent"))).contains("reconciliation"));
        let missing = crate::api::SubmissionList {
            missing_ids: Some(vec![K.into()]),
            ..Default::default()
        };
        assert_eq!(
            key_note(K, &missing).as_deref(),
            Some("core-api has no record of this id.")
        );
        assert_eq!(key_note(K, &crate::api::SubmissionList::default()), None);
    }

    #[test]
    fn the_banner_shows_core_apis_record_and_says_when_it_could_not_check() {
        let mut action = ActionState::default();
        action.keys.record("BTC-USD.X", RowAction::Close, K, "0.5");
        let out = html_with(action.clone(), Some(Ok(one(row("rejected", true, None)))));
        assert!(out.contains("refused by risk"), "{out}");
        assert!(out.contains("This browser"), "{out}");
        let out = html_with(action, Some(Err(())));
        assert!(
            out.contains("Could not check these with core-api."),
            "{out}"
        );
        assert!(!out.contains("broker will reject"), "{out}");
    }

    #[test]
    fn an_empty_store_renders_nothing_at_all() {
        // The banner must not be a permanent fixture -- an always-present
        // warning is one nobody reads.
        assert_eq!(html(ActionState::default()).trim(), "");
    }

    #[test]
    fn an_outstanding_key_renders_its_id_and_the_resolve_control() {
        // B4-BL4: this is the surface that does NOT depend on a table row, so
        // it survives the row leaving. The key id is on screen because the
        // operator has to find it in the blotter.
        let mut action = ActionState::default();
        action
            .keys
            .record("BTC-USD.X", RowAction::Close, "capy-1", "0.5");
        let out = html(action);
        assert!(out.contains("capy-1"), "{out}");
        assert!(out.contains("BTC-USD.X"), "{out}");
        assert!(out.contains("may or may not"), "{out}");
        assert!(out.contains(RESOLVE_LABEL), "{out}");
        assert!(out.contains("role=\"alert\""), "{out}");
    }

    #[test]
    fn a_cancel_key_would_not_be_described_as_a_close() {
        // Unreachable today (`CancelOrders` mints no key), but the match must
        // not be able to mislabel one if that ever changes.
        let mut key = close_key();
        key.action = RowAction::CancelOrders;
        let s = unresolved_summary(&key);
        assert!(s.contains("cancel"), "{s}");
        assert!(!s.contains("close"), "{s}");
    }
}
