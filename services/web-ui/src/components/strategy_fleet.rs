//! **What is running now** (gap #31): every activated strategy with its
//! liveness and halt, from `GET /strategy-fleet`, and every bot still
//! reporting a version with no pointer.
//!
//! Two rules carry the design:
//! - **A green chip only for a bot that is confirmed running and not
//!   halted.** The registry pointer alone is the false all-clear R-BL6 exists
//!   to prevent (`components::strategy_drift`), so "activated" never renders
//!   as healthy by itself.
//! - **No chip or heading says "live".** Chips are uppercased, and LIVE is the
//!   real-money mode word on the strip and the badge.
//!
//! A halt never hides liveness: a halted strategy whose pod also died shows
//! both, because both need action.

use dioxus::prelude::*;

use crate::api::{FleetRow, FleetView, UnactivatedRow};
use crate::components::strategy_drift::humanise_age;
use crate::components::ui::{chip_class, Tone};

/// The chips for one activated strategy: its liveness, then a halt if any.
/// A halted bot still beats, but it is not trading: it reads "Reporting",
/// never the green "Running".
pub fn fleet_chips(row: &FleetRow) -> Vec<(String, Tone)> {
    let halted = row.halted_at_ns.is_some();
    let liveness = match row.liveness.as_str() {
        "running" if halted => ("Reporting".to_string(), Tone::Neutral),
        "running" => ("Running".to_string(), Tone::Good),
        "starting" => ("Starting".to_string(), Tone::Info),
        "never_deployed" => ("Never deployed".to_string(), Tone::Bad),
        "stale" => ("Stopped reporting".to_string(), Tone::Bad),
        "wrong_version" => match row.reported_version {
            Some(r) => (format!("Reports v{r}"), Tone::Warn),
            // A fresh idle beat against an active pointer: idle, not another
            // version (the drift banner words it the same way).
            None => ("Idle, activation not picked up".to_string(), Tone::Warn),
        },
        // Shown, never dropped: a newer core-api's state is still a state.
        other => (other.to_string(), Tone::Neutral),
    };
    let mut out = vec![liveness];
    if halted {
        out.push(("Halted".to_string(), Tone::Alarm));
    }
    out
}

/// The chips for a bot reporting a version with no pointer.
pub fn unactivated_chips(row: &UnactivatedRow) -> Vec<(String, Tone)> {
    let mut out = vec![match row.state.as_str() {
        "stopping" => ("Stopping".to_string(), Tone::Info),
        "running_unactivated" => ("Running without activation".to_string(), Tone::Bad),
        other => (other.to_string(), Tone::Neutral),
    }];
    if row.halted_at_ns.is_some() {
        out.push(("Halted".to_string(), Tone::Alarm));
    }
    out
}

/// The factory table's Active cell for one registry row.
#[derive(Debug, Clone, PartialEq)]
pub enum ActiveCell {
    /// This exact version is the pointer: its fleet chips.
    Active(Vec<(String, Tone)>),
    /// Another version of the same strategy is the pointer.
    OtherVersionActive(i32),
    NotActive,
    /// The fleet could not be read: never blank, never "not active".
    Unknown,
}

pub fn active_cell(fleet: Option<&FleetView>, id: &str, version: i32) -> ActiveCell {
    let Some(fleet) = fleet else {
        return ActiveCell::Unknown;
    };
    match fleet.active.iter().find(|r| r.strategy_id == id) {
        Some(r) if r.active_version == version => ActiveCell::Active(fleet_chips(r)),
        Some(r) => ActiveCell::OtherVersionActive(r.active_version),
        None => ActiveCell::NotActive,
    }
}

/// "Running now", above the factory's tabs.
#[component]
pub fn RunningNow(view: Option<Result<FleetView, String>>) -> Element {
    rsx! {
        section { class: "mb-6 overflow-hidden rounded-xl border border-slate-200 bg-white",
            div { class: "border-b border-slate-200 px-4 py-2.5",
                h2 { class: "text-base font-semibold text-slate-900", "Running now" }
                p { class: "text-xs text-slate-500",
                    "Account-wide: every activated strategy on this platform's one broker account, and any bot still reporting a version after deactivation. Positions are account-level and shown on Trading."
                }
            }
            match view {
                None => rsx! {
                    p { class: "px-4 py-3 text-sm text-slate-500", "Checking what is running…" }
                },
                Some(Err(_)) => rsx! {
                    p { class: "bg-amber-50 px-4 py-3 text-sm text-amber-900", role: "status",
                        "Could not check what is running. This is unknown, not \"nothing is running\"."
                    }
                },
                Some(Ok(f)) if f.active.is_empty() && f.unactivated_running.is_empty() => rsx! {
                    p { class: "px-4 py-3 text-sm text-slate-500",
                        "No strategy is activated, and no bot reports running a version."
                    }
                },
                Some(Ok(f)) => rsx! {
                    div { class: "overflow-x-auto",
                        table { class: "min-w-full text-left text-[13px]",
                            thead { class: "bg-slate-100 text-xs text-slate-500",
                                tr {
                                    th { class: "px-4 py-2 font-medium", scope: "col", "Strategy" }
                                    th { class: "px-3 py-2 font-medium", scope: "col", "Version" }
                                    th { class: "px-3 py-2 font-medium", scope: "col", "State" }
                                    th { class: "px-3 py-2 font-medium", scope: "col", "Last beat" }
                                    th { class: "px-4 py-2 font-medium", scope: "col", "Activated" }
                                }
                            }
                            tbody { class: "divide-y divide-slate-200",
                                for r in f.active.iter() {
                                    tr { key: "a:{r.strategy_id}",
                                        th { class: "px-4 py-2.5 text-left font-mono font-semibold", scope: "row",
                                            Link {
                                                class: "text-brand-strong hover:underline",
                                                to: crate::screens::factory::strategy_detail_href(&r.strategy_id),
                                                "{r.strategy_id}"
                                            }
                                        }
                                        td { class: "px-3 py-2.5 font-mono", "v{r.active_version}" }
                                        td { class: "px-3 py-2.5",
                                            for (label , tone) in fleet_chips(r) {
                                                span {
                                                    key: "{label}",
                                                    class: "mr-1 {chip_class(tone)}",
                                                    title: if label == "Halted" { r.halt_reason.clone().unwrap_or_default() } else { String::new() },
                                                    "{label}"
                                                }
                                            }
                                        }
                                        td { class: "px-3 py-2.5 text-slate-600",
                                            match r.last_beat_age_secs {
                                                Some(s) => humanise_age(s),
                                                None => "never".to_string(),
                                            }
                                        }
                                        td { class: "px-4 py-2.5 text-slate-600",
                                            "{humanise_age(r.activation_age_secs)} by {r.activated_by}"
                                        }
                                    }
                                }
                                for r in f.unactivated_running.iter() {
                                    tr { key: "u:{r.strategy_id}",
                                        th { class: "px-4 py-2.5 text-left font-mono font-semibold", scope: "row",
                                            Link {
                                                class: "text-brand-strong hover:underline",
                                                to: crate::screens::factory::strategy_detail_href(&r.strategy_id),
                                                "{r.strategy_id}"
                                            }
                                        }
                                        td { class: "px-3 py-2.5 font-mono", "v{r.reported_version}" }
                                        td { class: "px-3 py-2.5",
                                            for (label , tone) in unactivated_chips(r) {
                                                span {
                                                    key: "{label}",
                                                    class: "mr-1 {chip_class(tone)}",
                                                    title: if label == "Halted" { r.halt_reason.clone().unwrap_or_default() } else { String::new() },
                                                    "{label}"
                                                }
                                            }
                                        }
                                        td { class: "px-3 py-2.5 text-slate-600", "{humanise_age(r.last_beat_age_secs)}" }
                                        td { class: "px-4 py-2.5 text-slate-500", "not activated" }
                                    }
                                }
                            }
                        }
                    }
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(liveness: &str, reported: Option<i32>, halted: bool) -> FleetRow {
        FleetRow {
            strategy_id: "mom-1".into(),
            active_version: 3,
            activated_by: "admin".into(),
            activated_at: "2026-10-08T12:00:00Z".into(),
            activation_age_secs: 3600,
            reported_version: reported,
            last_beat_age_secs: Some(20),
            liveness: liveness.into(),
            halted_at_ns: halted.then_some(42),
            halt_reason: halted.then(|| "daily loss kill".into()),
        }
    }

    fn view(rows: Vec<FleetRow>) -> FleetView {
        FleetView {
            stale_after_secs: 180,
            activation_grace_secs: 120,
            active: rows,
            unactivated_running: vec![],
        }
    }

    #[test]
    fn a_halt_adds_an_alarm_and_keeps_the_liveness_chip() {
        let chips = fleet_chips(&row("stale", Some(3), true));
        assert_eq!(
            chips,
            [
                ("Stopped reporting".to_string(), Tone::Bad),
                ("Halted".to_string(), Tone::Alarm)
            ]
        );
    }

    #[test]
    fn a_halted_bot_that_still_beats_is_never_green() {
        let chips = fleet_chips(&row("running", Some(3), true));
        assert!(chips.iter().all(|(_, t)| *t != Tone::Good), "{chips:?}");
        assert_eq!(
            chips,
            [
                ("Reporting".to_string(), Tone::Neutral),
                ("Halted".to_string(), Tone::Alarm)
            ]
        );
    }

    #[test]
    fn an_idle_wrong_version_has_its_own_copy() {
        assert_eq!(
            fleet_chips(&row("wrong_version", None, false))[0].0,
            "Idle, activation not picked up"
        );
        assert_eq!(
            fleet_chips(&row("wrong_version", Some(2), false))[0].0,
            "Reports v2"
        );
    }

    #[test]
    fn an_unknown_liveness_is_still_surfaced() {
        assert_eq!(
            fleet_chips(&row("rebooting", None, false))[0],
            ("rebooting".into(), Tone::Neutral)
        );
    }

    /// LIVE is the real-money word, and chips are uppercased.
    #[test]
    fn no_fleet_copy_says_live() {
        for l in [
            "running",
            "starting",
            "never_deployed",
            "stale",
            "wrong_version",
        ] {
            for (label, _) in fleet_chips(&row(l, None, true)) {
                assert!(!label.to_lowercase().contains("live"), "{label}");
            }
        }
        for state in ["stopping", "running_unactivated"] {
            let r = UnactivatedRow {
                strategy_id: "x".into(),
                reported_version: 1,
                last_beat_age_secs: 1,
                since_pointer_change_secs: None,
                state: state.into(),
                halted_at_ns: None,
                halt_reason: None,
            };
            for (label, _) in unactivated_chips(&r) {
                assert!(!label.to_lowercase().contains("live"), "{label}");
            }
        }
    }

    #[test]
    fn the_active_cell_is_green_only_when_running_and_not_halted() {
        // Any green chip at all is green: a cell holding a green chip beside
        // an alarm still shows the healthy colour.
        let green = |c: &ActiveCell| matches!(c, ActiveCell::Active(chips) if chips.iter().any(|(_, t)| *t == Tone::Good));
        assert!(green(&active_cell(
            Some(&view(vec![row("running", Some(3), false)])),
            "mom-1",
            3
        )));
        for r in [
            row("running", Some(3), true),
            row("never_deployed", None, false),
            row("stale", Some(3), false),
        ] {
            assert!(
                !green(&active_cell(Some(&view(vec![r.clone()])), "mom-1", 3)),
                "{r:?}"
            );
        }
    }

    #[test]
    fn the_active_cell_is_unknown_without_a_fleet_and_names_another_version() {
        assert_eq!(active_cell(None, "mom-1", 3), ActiveCell::Unknown);
        let f = view(vec![row("running", Some(3), false)]);
        assert_eq!(
            active_cell(Some(&f), "mom-1", 2),
            ActiveCell::OtherVersionActive(3)
        );
        assert_eq!(active_cell(Some(&f), "other", 1), ActiveCell::NotActive);
    }

    #[test]
    fn the_drift_banner_view_keeps_exactly_the_drift_kinds() {
        let f = view(vec![
            row("running", Some(3), false),
            row("starting", None, false),
            row("never_deployed", None, false),
            row("stale", Some(3), false),
            row("wrong_version", Some(2), false),
        ]);
        let kinds: Vec<_> = crate::api::drift_view_from_fleet(&f)
            .drifted
            .into_iter()
            .map(|d| d.kind)
            .collect();
        assert_eq!(kinds, ["never_deployed", "stale", "wrong_version"]);
    }

    #[test]
    fn the_fleet_decodes_core_apis_shape() {
        let f: FleetView = serde_json::from_str(
            r#"{"stale_after_secs":180,"activation_grace_secs":120,
               "active":[{"strategy_id":"mom-1","active_version":3,"activated_by":"admin",
                 "activated_at":"2026-10-08T12:00:00.123Z","activation_age_secs":60,
                 "reported_version":null,"last_beat_age_secs":null,"liveness":"starting",
                 "halted_at_ns":null,"halt_reason":null}],
               "unactivated_running":[{"strategy_id":"old","reported_version":2,
                 "last_beat_age_secs":10,"since_pointer_change_secs":null,
                 "state":"running_unactivated","halted_at_ns":null,"halt_reason":null}]}"#,
        )
        .unwrap();
        assert_eq!(f.active[0].liveness, "starting");
        assert_eq!(f.unactivated_running[0].reported_version, 2);
    }
}
