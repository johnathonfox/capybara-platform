//! **Sweep history** (gap #82): the emergency sweeps recorded on this
//! account, read back from core-api's `admin_actions` audit, so a sweep
//! fired from another tab, device or the MCP tools is visible here.
//!
//! Pure classification of the verbatim rows. Two rules:
//! - **A record that does not parse is never clean.** The strict
//!   [`PanicReport`] (its required fields are not defaulted) is the only
//!   reading of `result`; `{}`, `null`, an older shape without
//!   `unprotected`, or an unknown action becomes [`SweepRecord::Unreadable`].
//! - **A panic's start marker pairs only with the very next row.** Every
//!   sweep runs under one in-flight guard, so a `panic` completion is the
//!   row written right after its `panic_started`. A start with no such
//!   completion is reported as possibly interrupted, never folded into a
//!   later sweep. Never matched on username.

use crate::admin::panic::PanicReport;
use crate::api::{AdminActionView, NarrowSweep};

#[derive(Debug, Clone, PartialEq)]
pub enum SweepRecord {
    Panic {
        row: AdminActionView,
        report: PanicReport,
        started_ns: Option<i64>,
    },
    Narrow {
        row: AdminActionView,
        sweep: NarrowSweep,
        report: PanicReport,
    },
    /// A panic that recorded its start and never its completion: still
    /// running, or interrupted.
    PanicNoCompletion {
        row: AdminActionView,
    },
    Unreadable {
        row: AdminActionView,
        raw: String,
    },
}

impl SweepRecord {
    pub fn row(&self) -> &AdminActionView {
        match self {
            SweepRecord::Panic { row, .. }
            | SweepRecord::Narrow { row, .. }
            | SweepRecord::PanicNoCompletion { row }
            | SweepRecord::Unreadable { row, .. } => row,
        }
    }
}

fn report_of(row: &AdminActionView) -> Option<PanicReport> {
    serde_json::from_value(row.result.clone()).ok()
}

fn unreadable(row: &AdminActionView) -> SweepRecord {
    SweepRecord::Unreadable {
        row: row.clone(),
        raw: row.result.to_string(),
    }
}

/// `rows` newest first, as core-api returns them.
pub fn classify(rows: &[AdminActionView]) -> Vec<SweepRecord> {
    let mut out: Vec<SweepRecord> = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        match row.action.as_str() {
            "panic" => out.push(match report_of(row) {
                Some(report) => SweepRecord::Panic {
                    row: row.clone(),
                    report,
                    started_ns: None,
                },
                None => unreadable(row),
            }),
            "panic_started" => {
                // Its completion, if any, is the row just before it (newer,
                // and the next id).
                let prev = i.checked_sub(1).map(|j| &rows[j]);
                let pairs = prev.is_some_and(|p| p.action == "panic" && p.id == row.id + 1);
                if pairs {
                    // A completion WAS recorded, readable or not: an
                    // unreadable one already says "NOT a clean sweep", and
                    // "no completion recorded" would be false.
                    if let Some(SweepRecord::Panic { started_ns, .. }) = out.last_mut() {
                        *started_ns = Some(row.ts_ns);
                    }
                    continue;
                }
                out.push(SweepRecord::PanicNoCompletion { row: row.clone() });
            }
            "cancel_all" | "flatten_all" => {
                let sweep = if row.action == "cancel_all" {
                    NarrowSweep::CancelAllOrders
                } else {
                    NarrowSweep::FlattenAllPositions
                };
                out.push(match report_of(row) {
                    Some(report) => SweepRecord::Narrow {
                        row: row.clone(),
                        sweep,
                        report,
                    },
                    None => unreadable(row),
                });
            }
            _ => out.push(unreadable(row)),
        }
    }
    out
}

/// The action's name as the panic screen calls it.
pub fn action_label(action: &str) -> &'static str {
    match action {
        "panic" | "panic_started" => "Close everything",
        "cancel_all" => "Cancel all orders",
        "flatten_all" => "Close all positions",
        _ => "Unknown action",
    }
}

/// "3 days ago" style age from a recorded time, `None` without a clock (SSR).
pub fn recorded_age(ts_ns: i64, now_ms: f64) -> Option<String> {
    if now_ms <= 0.0 || ts_ns <= 0 {
        return None;
    }
    let secs = ((now_ms * 1_000_000.0) as i64 - ts_ns) / 1_000_000_000;
    let secs = secs.max(0);
    Some(match secs {
        s if s < 120 => format!("{s}s ago"),
        s if s < 7_200 => format!("{}m ago", s / 60),
        s if s < 172_800 => format!("{}h ago", s / 3_600),
        s => format!("{} days ago", s / 86_400),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(id: i64, action: &str, result: serde_json::Value) -> AdminActionView {
        AdminActionView {
            id,
            action: action.into(),
            username: "admin".into(),
            ts_ns: id * 1_000,
            result,
        }
    }

    fn report(unprotected: &[&str]) -> serde_json::Value {
        json!({"canceled": [], "flattened": [], "errors": [], "unprotected": unprotected})
    }

    #[test]
    fn a_panic_with_unprotected_positions_is_read_as_such() {
        let rec = classify(&[row(5, "panic", report(&["AAPL.US"]))]);
        match &rec[0] {
            SweepRecord::Panic { report, .. } => {
                assert_eq!(
                    crate::screens::admin_panic::sweep_banner_state(report),
                    crate::screens::admin_panic::SweepBannerState::Unprotected
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn narrow_sweeps_map_to_their_kind() {
        let rec = classify(&[
            row(2, "flatten_all", report(&[])),
            row(1, "cancel_all", report(&[])),
        ]);
        assert!(matches!(
            rec[0],
            SweepRecord::Narrow {
                sweep: NarrowSweep::FlattenAllPositions,
                ..
            }
        ));
        assert!(matches!(
            rec[1],
            SweepRecord::Narrow {
                sweep: NarrowSweep::CancelAllOrders,
                ..
            }
        ));
    }

    /// Never a clean sweep on a record that does not parse.
    #[test]
    fn anything_unparseable_is_unreadable() {
        let old_shape = json!({"canceled": [], "flattened": [], "errors": []});
        for (action, result) in [
            ("panic", json!({})),
            ("panic", serde_json::Value::Null),
            ("cancel_all", old_shape),
            ("reboot", report(&[])),
        ] {
            assert!(
                matches!(
                    classify(&[row(1, action, result.clone())])[0],
                    SweepRecord::Unreadable { .. }
                ),
                "{action} {result}"
            );
        }
    }

    #[test]
    fn a_start_pairs_only_with_the_next_ids_completion() {
        let rows = [
            row(12, "panic", report(&[])),
            row(11, "panic_started", json!({"status": "started"})),
            row(10, "panic_started", json!({"status": "started"})),
        ];
        let rec = classify(&rows);
        assert_eq!(rec.len(), 2);
        assert!(matches!(
            rec[0],
            SweepRecord::Panic {
                started_ns: Some(11_000),
                ..
            }
        ));
        assert!(matches!(&rec[1], SweepRecord::PanicNoCompletion { row } if row.id == 10));
        // The newest row a start: it has no completion yet.
        let rec = classify(&[row(20, "panic_started", json!({"status": "started"}))]);
        assert!(matches!(rec[0], SweepRecord::PanicNoCompletion { .. }));
    }

    #[test]
    fn a_start_folds_into_its_unreadable_completion() {
        let rows = [
            row(2, "panic", serde_json::Value::Null),
            row(1, "panic_started", json!({"status": "started"})),
        ];
        let rec = classify(&rows);
        assert_eq!(rec.len(), 1, "{rec:?}");
        assert!(matches!(&rec[0], SweepRecord::Unreadable { row, .. } if row.id == 2));
    }

    #[test]
    fn ages_read_coarsely_and_need_a_clock() {
        let now_ms = 1_760_000_000_000.0;
        let ts = |secs_ago: i64| (now_ms as i64) * 1_000_000 - secs_ago * 1_000_000_000;
        assert_eq!(recorded_age(ts(30), now_ms).as_deref(), Some("30s ago"));
        assert_eq!(
            recorded_age(ts(3 * 86_400), now_ms).as_deref(),
            Some("3 days ago")
        );
        assert_eq!(recorded_age(ts(30), 0.0), None, "no clock on the server");
    }
}
