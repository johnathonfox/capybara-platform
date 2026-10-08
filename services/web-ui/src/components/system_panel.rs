//! **Order path** (gap #45): is submission armed, is the reconcile backstop
//! running, and are broker order updates reaching the ledger? From
//! `/capabilities` and `GET /system/order-path`.
//!
//! Deployment and account facts, never per user (principle 9). The reconcile
//! row describes the core-api instance that answered (prod runs two), and the
//! broker-updates row is inferred from what core-api recorded: it cannot read
//! feed-handlers' flags. A failed read is a warning, never green.

use dioxus::prelude::*;

use crate::api::{BrokerUpdatesLiveness, OrderPathView, ReconcileLiveness};
use crate::components::capabilities::use_capabilities;
use crate::components::ui::{chip_class, Tone};
use crate::screens::dashboard::age_label;

fn ago(secs: Option<i64>) -> String {
    secs.map(|s| format!("{} ago", age_label(s.saturating_mul(1_000_000_000))))
        .unwrap_or_else(|| "never".to_string())
}

pub fn submit_chip(submit_enabled: Option<bool>) -> (Tone, String) {
    match submit_enabled {
        Some(true) => (Tone::Good, "Armed".into()),
        Some(false) => (Tone::Neutral, "Disarmed".into()),
        None => (Tone::Warn, "Unknown".into()),
    }
}

/// The reconcile row. Off is only alarming when orders can be placed.
pub fn reconcile_chip(r: &ReconcileLiveness, submit_enabled: Option<bool>) -> (Tone, String) {
    match r.kind.as_str() {
        "disabled" => (
            if submit_enabled == Some(true) {
                Tone::Bad
            } else {
                Tone::Neutral
            },
            "Off".into(),
        ),
        "starting" => (Tone::Neutral, "Starting".into()),
        "running" => (
            Tone::Good,
            format!("Running · last pass {}", ago(r.last_pass_age_secs)),
        ),
        "fetch_failing" => (
            Tone::Warn,
            format!(
                "Broker fetch failing · last pass {}",
                ago(r.last_pass_age_secs)
            ),
        ),
        "protection_failing" => (
            Tone::Alarm,
            format!(
                "Protection failing · {} failed / {} instruments uncovered",
                r.last_protect_failed.unwrap_or(0),
                r.last_uncovered_instruments.unwrap_or(0)
            ),
        ),
        "stalled" => (
            Tone::Bad,
            format!("Stalled · last pass {}", ago(r.last_pass_age_secs)),
        ),
        other => (Tone::Warn, format!("Unknown ({other})")),
    }
}

/// The broker-updates row. Unconfirmed with no reconcile is the worst case:
/// nothing will ever record the order's fate.
pub fn broker_updates_chip(
    b: &BrokerUpdatesLiveness,
    reconcile: &ReconcileLiveness,
) -> (Tone, String) {
    match b.kind.as_str() {
        "no_orders" => (Tone::Neutral, "Unverified · no order submitted yet".into()),
        "awaiting_ack" => (Tone::Neutral, "Awaiting the broker's first update".into()),
        "confirmed" => (
            Tone::Good,
            format!("Confirmed · last broker update {}", ago(b.last_stream_event_age_secs)),
        ),
        "reconcile_only" => (
            Tone::Warn,
            format!(
                "Reconcile only · the stream did not report the last order; fills arrive up to {}s late",
                reconcile.interval_secs.unwrap_or(0)
            ),
        ),
        "not_recording" => (
            Tone::Bad,
            "Not recording · neither the broker stream nor reconcile reached the order ledger (Kafka / OMS consumer)".into(),
        ),
        "unconfirmed" => (
            if reconcile.kind == "disabled" {
                Tone::Alarm
            } else {
                Tone::Bad
            },
            format!(
                "No broker update for the last order (submitted {})",
                ago(b.last_submitted_age_secs)
            ),
        ),
        other => (Tone::Warn, format!("Unknown ({other})")),
    }
}

#[component]
pub fn SystemPanel() -> Element {
    let caps = use_capabilities();
    let submit_enabled = caps().and_then(|r| r.ok()).map(|v| v.submit_enabled);
    let tick = crate::components::ui::use_tick(ORDER_PATH_REFRESH_MS);
    let res = use_resource(move || async move {
        let _ = tick();
        crate::api::order_path_status().await
    });
    let view = res().map(|r| r.map_err(|_| ()));
    rsx! {
        OrderPathCard { submit_enabled, view }
    }
}

pub const ORDER_PATH_REFRESH_MS: u32 = 30_000;

#[component]
pub fn OrderPathCard(
    submit_enabled: Option<bool>,
    view: Option<Result<OrderPathView, ()>>,
) -> Element {
    let (s_tone, s_text) = submit_chip(submit_enabled);
    rsx! {
        section { class: "mb-6 rounded-xl border border-slate-200 bg-white p-4",
            h2 { class: "mb-1 text-base font-semibold text-slate-900", "Order path · this deployment (account-wide)" }
            dl { class: "grid gap-x-4 gap-y-2 text-sm sm:grid-cols-[14rem_1fr]",
                dt { class: "text-slate-500", "Order submission" }
                dd { span { class: chip_class(s_tone), "{s_text}" } }
                match view {
                    None => rsx! {
                        dt { class: "text-slate-500", "Backstop and broker updates" }
                        dd { class: "text-slate-500", "Checking order path…" }
                    },
                    Some(Err(())) => rsx! {
                        dt { class: "text-slate-500", "Backstop and broker updates" }
                        dd { class: "text-amber-800", role: "status",
                            "Could not read order-path status. This is not a clean bill of health."
                        }
                    },
                    Some(Ok(v)) => {
                        let (r_tone, r_text) = reconcile_chip(&v.reconcile, submit_enabled);
                        let (b_tone, b_text) = broker_updates_chip(&v.broker_updates, &v.reconcile);
                        rsx! {
                            dt { class: "text-slate-500", title: "Recovers fills the broker stream missed and re-arms protection. Describes the core-api instance that answered.",
                                "Reconcile and protection backstop (this core-api instance)"
                            }
                            dd { span { class: chip_class(r_tone), "{r_text}" } }
                            dt { class: "text-slate-500", title: "Inferred from the updates core-api recorded; it cannot read feed-handlers' settings.",
                                "Broker order updates"
                            }
                            dd { span { class: chip_class(b_tone), "{b_text}" } }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(kind: &str) -> ReconcileLiveness {
        ReconcileLiveness {
            enabled: kind != "disabled",
            interval_secs: Some(60),
            last_pass_age_secs: Some(12),
            last_fetch_ok: Some(true),
            last_protect_failed: Some(2),
            last_uncovered_instruments: Some(1),
            kind: kind.into(),
        }
    }

    fn upd(kind: &str) -> BrokerUpdatesLiveness {
        BrokerUpdatesLiveness {
            ack_grace_secs: 120,
            last_stream_event_age_secs: Some(300),
            last_reconcile_event_age_secs: None,
            last_submitted_age_secs: Some(360),
            kind: kind.into(),
        }
    }

    #[test]
    fn reconcile_off_is_bad_only_when_armed() {
        assert_eq!(reconcile_chip(&rec("disabled"), Some(true)).0, Tone::Bad);
        assert_eq!(
            reconcile_chip(&rec("disabled"), Some(false)).0,
            Tone::Neutral
        );
        assert_eq!(reconcile_chip(&rec("running"), Some(true)).0, Tone::Good);
        let (t, text) = reconcile_chip(&rec("protection_failing"), Some(true));
        assert_eq!(t, Tone::Alarm);
        assert!(
            text.contains("2 failed / 1 instruments uncovered"),
            "{text}"
        );
        let (t, text) = reconcile_chip(&rec("fetch_failing"), Some(true));
        assert_eq!(t, Tone::Warn);
        assert!(
            !text.contains("still ran"),
            "no claim the backstop succeeded"
        );
        assert_eq!(reconcile_chip(&rec("stalled"), Some(true)).0, Tone::Bad);
        assert_eq!(reconcile_chip(&rec("rebooting"), Some(true)).0, Tone::Warn);
    }

    #[test]
    fn broker_update_chips_never_go_green_without_a_stream_update() {
        assert_eq!(
            broker_updates_chip(&upd("confirmed"), &rec("running")).0,
            Tone::Good
        );
        for k in [
            "no_orders",
            "awaiting_ack",
            "reconcile_only",
            "not_recording",
            "unconfirmed",
            "x",
        ] {
            assert_ne!(
                broker_updates_chip(&upd(k), &rec("running")).0,
                Tone::Good,
                "{k}"
            );
        }
        assert_eq!(
            broker_updates_chip(&upd("unconfirmed"), &rec("disabled")).0,
            Tone::Alarm
        );
        assert_eq!(
            broker_updates_chip(&upd("unconfirmed"), &rec("running")).0,
            Tone::Bad
        );
        assert!(broker_updates_chip(&upd("not_recording"), &rec("running"))
            .1
            .contains("OMS consumer"));
    }

    /// The shape `GET /system/order-path` answers (captured from the
    /// core-api route test's body).
    #[test]
    fn the_order_path_view_decodes() {
        let v: OrderPathView = serde_json::from_str(
            r#"{"reconcile":{"enabled":false,"scope":"instance","interval_secs":null,
                "stale_after_secs":300,"last_pass_age_secs":null,"last_fetch_ok":null,
                "last_protect_failed":null,"last_uncovered_instruments":null,"kind":"disabled"},
               "broker_updates":{"ack_grace_secs":120,"last_stream_event_age_secs":null,
                "last_reconcile_event_age_secs":null,"last_submitted_age_secs":600,
                "last_submitted_stream_seen":false,"last_submitted_reconcile_seen":false,
                "kind":"unconfirmed"}}"#,
        )
        .unwrap();
        assert_eq!(v.reconcile.kind, "disabled");
        assert_eq!(v.broker_updates.last_submitted_age_secs, Some(600));
    }

    #[test]
    fn a_failed_read_renders_as_a_warning_never_green() {
        let html = crate::testing::render(
            OrderPathCard,
            OrderPathCardProps {
                submit_enabled: Some(true),
                view: Some(Err(())),
            },
        );
        assert!(html.contains("not a clean bill of health"), "{html}");
    }
}
