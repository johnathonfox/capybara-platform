//! **Unconfirmed order submissions** (gap #11): orders core-api sent, or
//! began to send, whose fate it never learned. Server-backed and
//! account-wide, so it survives a reload, a closed tab and another device,
//! unlike `crate::components::unresolved_keys`, which only knows this
//! browser's closes.
//!
//! A `pending` row younger than core-api's settle bound may still be in the
//! send path, so it is "still being sent", never an alarm. Once settled it
//! is unconfirmed: it may or may not have reached the broker, and no copy
//! here picks a side without evidence. The evidence is the OMS ledger (the
//! broker feed recorded the id: it was placed) or an on-demand broker
//! lookup, which answers but never writes the row; resolving rows stays
//! reconcile's job.
//!
//! Rendered whatever the arm says: a disarmed deployment's operator still
//! needs to read it. Only the lookup needs the arm, so only the button hides.

use std::collections::BTreeMap;

use dioxus::prelude::*;

use crate::api::{BrokerLookupView, SubmissionList, SubmissionView};
use crate::components::ui::{BTN_ROW, MICRO_LABEL};

/// `None` loading, `Some(Err(()))` the read failed.
pub type SubmissionsFetch = Option<Result<SubmissionList, ()>>;

#[derive(Debug, Clone, PartialEq)]
pub enum Lookup {
    InFlight,
    Done(Result<BrokerLookupView, ()>),
}

/// A lookup and the version of the row it was asked for: an answer about an
/// earlier send is never shown against a re-sent one.
#[derive(Debug, Clone, PartialEq)]
pub struct AskedLookup {
    pub updated_ns: i64,
    pub lookup: Lookup,
}

fn age_text(age_ms: i64) -> String {
    crate::screens::dashboard::age_label(age_ms.saturating_mul(1_000_000))
}

/// "BUY 0.0001 BTC-USD.X · limit @ 64000.10", verbatim decimals.
pub fn order_line(s: &SubmissionView) -> String {
    let size = match (&s.qty, &s.notional) {
        (Some(q), _) => q.clone(),
        (None, Some(n)) => format!("${n}"),
        (None, None) => "?".to_string(),
    };
    let mut out = format!(
        "{} {} {}",
        s.side.to_ascii_uppercase(),
        size,
        s.instrument_id
    );
    if let Some(t) = &s.order_type {
        out.push_str(&format!(" · {t}"));
    }
    if let Some(px) = &s.limit_price {
        out.push_str(&format!(" @ {px}"));
    }
    if let Some(px) = &s.stop_price {
        out.push_str(&format!(" stop {px}"));
    }
    out
}

/// "Bot · mom-1 v3", "Manual".
pub fn origin_text(s: &SubmissionView) -> String {
    let (label, _) = crate::screens::trading::origin_label(&s.origin.to_ascii_lowercase());
    match (&s.strategy_id, s.strategy_version) {
        (Some(id), Some(v)) => format!("{label} · {id} v{v}"),
        (Some(id), None) => format!("{label} · {id}"),
        _ => label.to_string(),
    }
}

/// What is known about a settled pending row, before any lookup.
pub fn pending_line(s: &SubmissionView) -> String {
    match &s.oms_status {
        Some(st) => {
            format!("The platform's broker feed recorded this order ({st}). It was placed.")
        }
        None => format!(
            "Submitted {} ago and never confirmed. It may or may not have reached the broker.",
            age_text(s.age_ms)
        ),
    }
}

/// A failed row's line. The OMS ledger outranks the failed mark: if the
/// broker feed recorded the id, the order was placed, whatever was marked.
pub fn failed_line(s: &SubmissionView) -> String {
    if let Some(st) = &s.oms_status {
        return format!(
            "Marked failed, but the platform's broker feed recorded this order ({st}): it was placed."
        );
    }
    match s.evidence.as_deref() {
        Some("broker_absent") => {
            "Failed: at submit time the broker answered that no order existed under this id.".into()
        }
        Some("reconcile_absent") => "Failed: reconciliation did not find it at the broker.".into(),
        _ => "Failed.".into(),
    }
}

pub fn lookup_line(r: &Result<BrokerLookupView, ()>) -> String {
    match r {
        Ok(v) if v.at_broker => format!(
            "The broker holds this order (status: {}). It was placed.",
            v.broker_status.as_deref().unwrap_or("unknown")
        ),
        Ok(v) if v.conclusive => "The broker holds no order under this id.".to_string(),
        Ok(_) => "No order yet — it may still be in flight; ask again shortly.".to_string(),
        Err(()) => "The broker could not be asked. Nothing is known yet.".to_string(),
    }
}

/// Whether a row offers "Ask the broker": unknown fate, nothing recorded it.
pub fn askable(s: &SubmissionView) -> bool {
    match s.status.as_str() {
        "pending" | "failed" => s.settled && s.oms_status.is_none(),
        _ => false,
    }
}

#[component]
pub fn UnconfirmedSubmissions(
    list: ReadSignal<SubmissionsFetch>,
    can_lookup: ReadSignal<bool>,
    on_definite: EventHandler<()>,
) -> Element {
    let mut lookups = use_signal(BTreeMap::<String, AskedLookup>::new);
    let ask = move |(id, updated_ns): (String, i64)| {
        let in_flight = matches!(
            lookups.read().get(&id),
            Some(AskedLookup { lookup: Lookup::InFlight, updated_ns: v }) if *v == updated_ns
        );
        if in_flight {
            return;
        }
        lookups.write().insert(
            id.clone(),
            AskedLookup {
                updated_ns,
                lookup: Lookup::InFlight,
            },
        );
        spawn(async move {
            let r = crate::api::submission_at_broker(id.clone())
                .await
                .map_err(|_| ());
            let placed = matches!(&r, Ok(v) if v.at_broker);
            lookups.write().insert(
                id,
                AskedLookup {
                    updated_ns,
                    lookup: Lookup::Done(r),
                },
            );
            if placed {
                on_definite.call(());
            }
        });
    };
    // An answer is shown only against the row version it was asked for.
    let lookup_for = |s: &SubmissionView, state: &BTreeMap<String, AskedLookup>| {
        state
            .get(&s.client_order_id)
            .filter(|a| a.updated_ns == s.updated_ns)
            .map(|a| a.lookup.clone())
    };
    let list = match list() {
        None => return rsx! {},
        Some(Err(())) => {
            return rsx! {
                p { class: "mb-4 rounded-md bg-amber-50 p-3 text-sm text-amber-900", role: "status",
                    "Could not check for unconfirmed order submissions. That is not the same as none."
                }
            }
        }
        Some(Ok(l)) => l,
    };
    let settled: Vec<SubmissionView> = list
        .submissions
        .iter()
        .filter(|s| s.status == "pending" && s.settled)
        .cloned()
        .collect();
    let sending = list
        .submissions
        .iter()
        .filter(|s| s.status == "pending" && !s.settled)
        .count();
    let failed: Vec<SubmissionView> = list
        .submissions
        .iter()
        .filter(|s| s.status == "failed")
        .cloned()
        .collect();
    if settled.is_empty() && sending == 0 && failed.is_empty() {
        return rsx! {};
    }
    let shown = list.submissions.len() as i64;
    let total = list.total;
    let can = can_lookup();
    let state = lookups();
    rsx! {
        div { class: "mb-4",
            if !settled.is_empty() {
                div { class: "rounded-md border border-amber-300 bg-amber-50 p-3 text-sm text-amber-900", role: "alert",
                    div { class: "flex flex-wrap items-baseline gap-x-3",
                        p { class: "font-semibold", "Unconfirmed order submissions" }
                        span { class: MICRO_LABEL, "Account-wide" }
                    }
                    ul { class: "mt-2 space-y-2",
                        for s in settled.iter() {
                            SubmissionItem {
                                key: "{s.client_order_id}",
                                s: s.clone(),
                                can_lookup: can,
                                lookup: lookup_for(s, &state),
                                on_ask: ask,
                            }
                        }
                    }
                    p { class: "mt-2 text-xs",
                        "Every order sent from any browser, device, bot or the MCP tools. Protective stops core-api places after a fill are not listed here: see the Stop column."
                    }
                }
            }
            if sending > 0 {
                p { class: "mt-2 text-xs text-slate-500", role: "status",
                    "{sending} order submission(s), account-wide (any browser, bot or the MCP tools), still being sent."
                }
            }
            if total > shown {
                p { class: "mt-1 text-xs text-amber-800", "Showing {shown} of {total} account-wide submissions." }
            }
            if !failed.is_empty() {
                details { class: "mt-2 text-sm text-slate-700",
                    summary { class: "cursor-pointer text-xs text-slate-500",
                        "Recently failed submissions ({failed.len()}), account-wide"
                    }
                    ul { class: "mt-1 space-y-2",
                        for s in failed.iter() {
                            SubmissionItem {
                                key: "{s.client_order_id}",
                                s: s.clone(),
                                can_lookup: can,
                                lookup: lookup_for(s, &state),
                                on_ask: ask,
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn SubmissionItem(
    s: SubmissionView,
    can_lookup: bool,
    lookup: Option<Lookup>,
    on_ask: EventHandler<(String, i64)>,
) -> Element {
    let line = if s.status == "failed" {
        failed_line(&s)
    } else {
        pending_line(&s)
    };
    let in_flight = matches!(lookup, Some(Lookup::InFlight));
    let answer = match &lookup {
        Some(Lookup::Done(r)) => Some(lookup_line(r)),
        _ => None,
    };
    let id = s.client_order_id.clone();
    let version = s.updated_ns;
    rsx! {
        li {
            div { class: "flex flex-wrap items-baseline gap-x-3 gap-y-1",
                span { class: "font-medium", "{order_line(&s)}" }
                span { class: "text-xs", "{origin_text(&s)}" }
                span { class: "text-xs", "{age_text(s.age_ms)} ago" }
                span { class: "font-mono text-xs", "{s.client_order_id}" }
            }
            p { class: "mt-0.5", "{line}" }
            if can_lookup && askable(&s) {
                button {
                    r#type: "button",
                    class: BTN_ROW,
                    disabled: in_flight,
                    "aria-label": "Ask the broker about {s.client_order_id}",
                    onclick: move |_| on_ask.call((id.clone(), version)),
                    if in_flight { "Asking…" } else { "Ask the broker" }
                }
            }
            if let Some(a) = answer {
                p { class: "mt-0.5 font-medium", role: "status", "{a}" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "capy-6f1c2b9e-1d2a-4c3b-9e8f-0a1b2c3d4e5f";

    fn sub(status: &str, settled: bool) -> SubmissionView {
        SubmissionView {
            client_order_id: ID.into(),
            instrument_id: "BTC-USD.X".into(),
            side: "BUY".into(),
            status: status.into(),
            http_status: None,
            broker_order_id: None,
            order_type: Some("limit".into()),
            qty: Some("0.00010000".into()),
            notional: None,
            limit_price: Some("64000.10".into()),
            stop_price: None,
            origin: "MANUAL".into(),
            strategy_id: None,
            strategy_version: None,
            idea_id: None,
            age_ms: 600_000,
            updated_ns: 1,
            settled,
            oms_status: None,
            oms_filled_qty: None,
            evidence: None,
        }
    }

    /// The exact body core-api's list route answers (submissions.rs).
    #[test]
    fn the_list_decodes() {
        let l: SubmissionList = serde_json::from_str(&format!(
            r#"{{"total":1,"settle_ms":240000,"submissions":[{{"client_order_id":"{ID}",
              "instrument_id":"BTC-USD.X","side":"BUY","status":"pending","http_status":null,
              "broker_order_id":null,"order_type":"limit","qty":"0.00010000","notional":null,
              "limit_price":"64000.10","stop_price":null,"origin":"BOT","strategy_id":"mom-1",
              "strategy_version":3,"idea_id":null,"ts_submitted_ns":1,"updated_ns":2,
              "age_ms":600000,"settled":true,"oms_status":null,"oms_filled_qty":null,
              "evidence":null}}]}}"#
        ))
        .unwrap();
        assert_eq!(l.submissions[0].qty.as_deref(), Some("0.00010000"));
        assert_eq!(l.missing_ids, None);
        let v: BrokerLookupView = serde_json::from_str(&format!(
            r#"{{"client_order_id":"{ID}","submission_status":"pending","at_broker":false,
              "broker_order_id":null,"broker_status":null,"conclusive":true}}"#
        ))
        .unwrap();
        assert!(v.conclusive);
    }

    #[test]
    fn a_pending_row_never_says_it_was_placed_without_evidence() {
        let s = sub("pending", true);
        let line = pending_line(&s);
        assert!(line.contains("may or may not"), "{line}");
        assert!(!line.contains("was placed"), "{line}");
        let recorded = SubmissionView {
            oms_status: Some("FILLED".into()),
            ..sub("pending", true)
        };
        assert!(pending_line(&recorded).contains("It was placed."));
        assert!(
            !askable(&recorded),
            "nothing to ask once the feed recorded it"
        );
    }

    #[test]
    fn failure_evidence_reads_differently() {
        let absent = SubmissionView {
            evidence: Some("broker_absent".into()),
            ..sub("failed", true)
        };
        let recon = SubmissionView {
            evidence: Some("reconcile_absent".into()),
            ..sub("failed", true)
        };
        assert_ne!(failed_line(&absent), failed_line(&recon));
        assert!(
            failed_line(&absent).contains("at submit time"),
            "past tense"
        );
        // Settled failed rows can be re-asked either way.
        assert!(askable(&absent));
        assert!(askable(&recon));
        assert!(!askable(&sub("pending", false)), "still being sent");
        // The broker feed recorded it: placed, whatever was marked, and
        // nothing to ask.
        let recorded = SubmissionView {
            oms_status: Some("FILLED".into()),
            ..absent
        };
        let line = failed_line(&recorded);
        assert!(
            line.contains("it was placed") && line.contains("FILLED"),
            "{line}"
        );
        assert!(!line.starts_with("Failed"), "{line}");
        assert!(!askable(&recorded));
    }

    #[test]
    fn lookup_answers_pick_a_side_only_on_evidence() {
        let v = |at, conclusive| BrokerLookupView {
            client_order_id: ID.into(),
            submission_status: "pending".into(),
            at_broker: at,
            broker_order_id: None,
            broker_status: Some("filled".into()),
            conclusive,
        };
        assert!(lookup_line(&Ok(v(true, true))).contains("It was placed"));
        assert_eq!(
            lookup_line(&Ok(v(false, true))),
            "The broker holds no order under this id."
        );
        assert!(lookup_line(&Ok(v(false, false))).contains("may still be in flight"));
        assert!(lookup_line(&Err(())).contains("Nothing is known"));
    }

    #[test]
    fn lines_are_verbatim_and_origin_names_the_strategy() {
        let s = sub("pending", true);
        assert_eq!(
            order_line(&s),
            "BUY 0.00010000 BTC-USD.X · limit @ 64000.10"
        );
        let bot = SubmissionView {
            origin: "BOT".into(),
            strategy_id: Some("mom-1".into()),
            strategy_version: Some(3),
            ..sub("pending", true)
        };
        assert_eq!(origin_text(&bot), "Bot · mom-1 v3");
        assert_eq!(origin_text(&s), "Manual");
    }

    #[derive(Props, Clone, PartialEq)]
    struct HarnessProps {
        fetch: SubmissionsFetch,
        can_lookup: bool,
    }

    #[allow(non_snake_case)]
    fn Harness(p: HarnessProps) -> Element {
        let fetch = use_signal(|| p.fetch.clone());
        let can = use_signal(|| p.can_lookup);
        rsx! {
            UnconfirmedSubmissions {
                list: ReadSignal::from(fetch),
                can_lookup: ReadSignal::from(can),
                on_definite: move |_| {},
            }
        }
    }

    fn html(fetch: SubmissionsFetch, can_lookup: bool) -> String {
        crate::testing::render(Harness, HarnessProps { fetch, can_lookup })
    }

    fn list(subs: Vec<SubmissionView>, total: i64) -> SubmissionsFetch {
        Some(Ok(SubmissionList {
            total,
            settle_ms: 240_000,
            submissions: subs,
            missing_ids: None,
        }))
    }

    #[test]
    fn a_failed_read_says_so_and_nothing_is_never_a_banner() {
        assert!(html(Some(Err(())), true).contains("Could not check"));
        assert_eq!(html(None, true).trim(), "");
        assert_eq!(html(list(vec![], 0), true).trim(), "");
    }

    #[test]
    fn rows_still_being_sent_are_not_an_alert() {
        let out = html(list(vec![sub("pending", false)], 1), true);
        assert!(out.contains("still being sent"), "{out}");
        assert!(!out.contains("role=\"alert\""), "{out}");
    }

    #[test]
    fn a_settled_row_alerts_account_wide_and_offers_the_lookup_only_when_armed() {
        let out = html(list(vec![sub("pending", true)], 3), true);
        assert!(out.contains("role=\"alert\""), "{out}");
        assert!(out.contains("Account-wide"), "{out}");
        assert!(out.contains("Ask the broker"), "{out}");
        assert!(
            out.contains("Showing 1 of 3 account-wide submissions."),
            "{out}"
        );
        let disarmed = html(list(vec![sub("pending", true)], 1), false);
        assert!(
            disarmed.contains("Unconfirmed order submissions"),
            "{disarmed}"
        );
        assert!(!disarmed.contains("Ask the broker"), "{disarmed}");
        let bot = SubmissionView {
            origin: "BOT".into(),
            ..sub("pending", true)
        };
        assert!(html(list(vec![bot], 1), true).contains("Bot"));
    }
}
