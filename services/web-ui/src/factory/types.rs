//! Wire types for the strategy registry's three GET endpoints, plus the two
//! decoding rules that are easy to get wrong.
//!
//! **Violations are EXTERNALLY tagged.** `promotion::check::Violation` uses
//! serde's default struct-variant form: a single-key object keyed by the Rust
//! variant name, whose value is the variant's own fields — never a flat
//! `{kind, ...}`. A flat-shape assumption renders every violation blank, and
//! violations are the entire reason a rejected strategy is legible.
//!
//! **`spec` and `report` are opaque.** Both are jsonb written by a pipeline
//! whose spec version can change (v0.1 vs v0.2 differ). Every field inside is
//! optional; the screens render what is present plus the raw JSON, and must
//! never fail on an unfamiliar shape.
//!
//! **Metrics are decimal strings.** `sharpe`, `max_drawdown_pct`,
//! `total_return_pct`, `stated`, `recomputed` are all `String` on the wire and
//! render verbatim (CLAUDE.md #4). `num_trades` is a real number.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// `strategies.status`. Mirrors
/// `services/core-api/src/strategy_registry/db.rs`'s `StrategyStatus`
/// exactly, including its `#[serde(rename_all = "snake_case")]` — and MUST
/// keep mirroring it. The two enums live in separate crates with zero
/// compile-time linkage, so nothing else would catch a future divergence: a
/// fifth, multi-word status (e.g. `NeedsReview`) would serialize as
/// `needs_review` under `snake_case` but `needsreview` under `lowercase`,
/// and picking the wrong one here would silently break deserialization for
/// every row at that status, in production, with no build-time signal. For
/// the current four single-word variants the two attributes are
/// wire-identical, so this only matters going forward — pinned directly
/// rather than assumed (see `strategy_status_serializes_snake_case` below).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StrategyStatus {
    Candidate,
    Approved,
    Rejected,
    Retired,
}

/// All four statuses core-api's `?status=` filter recognizes.
///
/// **This is the wire vocabulary, not the UI's.** It is what `status_wire`
/// must cover and what a `strategies.status` column can legally hold. The set
/// the screen renders tabs for is [`TAB_STATUSES`], which is smaller — see
/// there.
pub const ALL_STATUSES: [StrategyStatus; 4] = [
    StrategyStatus::Candidate,
    StrategyStatus::Approved,
    StrategyStatus::Rejected,
    StrategyStatus::Retired,
];

/// The statuses `/factory` offers as tabs — **`Retired` deliberately absent**
/// (R-BL3).
///
/// Nothing in this system can produce a retired strategy: `Verdict::to_status`
/// (`core-api/src/strategy_registry/db.rs`) maps only Pass → Approved and
/// Fail → Rejected, and nothing else writes `strategies.status`. So the tab
/// advertised a lifecycle state the platform does not have, and an operator
/// clicking it learned only that nothing is retired — true by construction
/// rather than by observation.
///
/// **Retirement is not being built now; that is a decision, not an
/// oversight** (operator, 2026-08-02: "no not at the moment, we can do
/// retirement later"). The honest rendering of "we have no such concept" is to
/// not offer the filter.
///
/// **[`StrategyStatus::Retired`] itself stays**, and that is not
/// inconsistency: it is core-api's wire vocabulary (`is_known_status` still
/// accepts `"retired"`) and a value the `strategies.status` column can hold.
/// Deleting the variant would mean web-ui could not *parse* a retired row if
/// one ever appeared — turning a UI simplification into a deserialization
/// failure. It still renders a label and a chip; it is simply not a filter you
/// can pick. When retirement is built, add it back here and the tab returns.
pub const TAB_STATUSES: [StrategyStatus; 3] = [
    StrategyStatus::Candidate,
    StrategyStatus::Approved,
    StrategyStatus::Rejected,
];

/// Display string for a status tab/badge.
///
/// # This capitalizes; the wire does not (F-BL6)
///
/// core-api sends `"approved"`, and `StrategyStatus` serializes back as
/// `snake_case` (pinned by [`tests::strategy_status_serializes_snake_case`]).
/// This function renders `"Approved"` for display only. **Nothing round-trips
/// through here** — `screens::factory::status_wire` builds the `?status=`
/// query value from its own hand-matched arms, so capitalizing here cannot
/// leak into a request.
///
/// Recorded because this repo's standard for a cosmetic presentation choice is
/// *disclose or revert*: SP4 disclosed and test-pinned the raw-JSON
/// alphabetization in `strategy_detail::spec_json_pretty` and left this
/// equally cosmetic transformation undocumented and unpinned. It is a
/// defensible choice — it is simply this codebase's own, and no longer a match
/// for any reference implementation, since `web/` was deleted in SP5.
/// [`tests::status_label_is_the_wire_value_capitalized`] pins the relationship.
/// The chip tone for a status (UI review: every status used to wear the same
/// slate chip, so Candidate, Approved and Rejected looked identical).
pub fn status_tone(status: StrategyStatus) -> crate::components::ui::Tone {
    use crate::components::ui::Tone;
    match status {
        StrategyStatus::Candidate => Tone::Warn,
        StrategyStatus::Approved => Tone::Good,
        StrategyStatus::Rejected => Tone::Bad,
        StrategyStatus::Retired => Tone::Neutral,
    }
}

pub fn status_label(status: StrategyStatus) -> &'static str {
    match status {
        StrategyStatus::Candidate => "Candidate",
        StrategyStatus::Approved => "Approved",
        StrategyStatus::Rejected => "Rejected",
        StrategyStatus::Retired => "Retired",
    }
}

/// A promotion report's `verdict` field. Wire form is capitalized
/// (`"Pass"`/`"Fail"`) — serde's default unit-variant `Serialize` output,
/// matching `promotion::check::Verdict` exactly; pinned directly rather than
/// assumed (see `verdict_serializes_capitalized` below).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Verdict {
    Pass,
    Fail,
}

/// One row from `GET /strategies` / `GET /strategies/:id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StrategyRow {
    pub id: String,
    pub version: i32,
    /// Opaque — never model the interior. A future spec version must not
    /// break this screen.
    pub spec: Value,
    pub status: StrategyStatus,
    /// RFC3339 on the wire, displayed verbatim — no date crate.
    pub created_at: String,
}

/// One row from `GET /strategies/:id/promotions`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PromotionRow {
    pub promotion_id: i64,
    pub id: String,
    pub version: i32,
    /// Opaque — never model the interior. Read `violation_kind` /
    /// `violation_detail` for its `violations` array; everything else is
    /// rendered as raw JSON.
    pub report: Value,
    pub verdict: Verdict,
    pub created_at: String,
}

/// One version's figure from `GET /strategies/:id/pnl` (gap #34).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VersionPnlView {
    /// `None` is the unrecorded bucket: orders sent without a version. It is
    /// never version 1, and must never be displayed as one.
    pub version: Option<i32>,
    /// A decimal string, rendered from the wire (CLAUDE.md #4).
    pub realized_pnl: String,
}

/// `GET /strategies/:id/pnl`: realized P&L per version, attributed by the
/// leaderboard's FIFO rule (`core-api/src/strategy_registry/pnl.rs`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StrategyPnlView {
    pub id: String,
    /// Always true from core-api. The page labels the figures ATTRIBUTED
    /// whatever this says: they are never the broker's cash.
    #[serde(default)]
    pub attributed: bool,
    /// The leaderboard's own `realized_pnl` for this id.
    pub realized_pnl_total: String,
    /// Newest version first, the unrecorded bucket last; only versions that
    /// closed a lot.
    #[serde(default)]
    pub by_version: Vec<VersionPnlView>,
    #[serde(default)]
    pub handovers: u64,
    /// Account-wide orders that moved shares no realized figure can count:
    /// a fill with no fill price or no side (BACKLOG F-23).
    #[serde(default)]
    pub filled_orders_not_counted: i64,
}

/// The backtest block of an already-persisted promotion report, decoded for
/// display. All fields optional — a report can omit any of them, and
/// `Option<T>` fields deserialize to `None` on a missing key with no
/// `#[serde(default)]` needed. `sharpe`, `max_drawdown_pct`, and
/// `total_return_pct` are decimal strings (CLAUDE.md #4); `num_trades` is
/// `u32` to mirror the writer, `crates/promotion/src/report.rs`'s
/// `BacktestSummary::num_trades` (JSON has no integer width, so this is
/// belt-and-suspenders, but the rest of this module mirrors the source
/// tightly and there's no reason not to here too).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BacktestSummary {
    pub sharpe: Option<String>,
    pub max_drawdown_pct: Option<String>,
    pub total_return_pct: Option<String>,
    pub num_trades: Option<u32>,
}

/// Fallback kind for a violation object with no keys at all — should not
/// happen against a real `promotion::check::Violation` serialization, but
/// this module must not panic on it.
const UNKNOWN_VIOLATION_KIND: &str = "violation";

/// The sole key of an externally-tagged violation object — the Rust variant
/// name (e.g. `"StatedNeqRecomputed"`) — or a stable fallback if the object
/// has no keys (or is not an object at all).
///
/// Port-fidelity note: a real `promotion::check::Violation` serialization
/// always has exactly one key, so this only matters for already-malformed
/// data. For a malformed *multi-key* object, this returns `serde_json::Map`'s
/// iteration order, which for the default (non-`preserve_order`) `serde_json`
/// build is alphabetical (`BTreeMap`-backed) — unlike React's
/// `violationKind`, which returns `Object.keys(v)[0]` in JSON-source order.
/// Deliberately not changed to match: fixing it would mean either sorting to
/// match a JS engine's insertion-order semantics (fragile) or adding
/// `serde_json/preserve_order` workspace-wide for one unreachable-in-practice
/// case.
pub fn violation_kind(v: &Value) -> String {
    v.as_object()
        .and_then(|m| m.keys().next())
        .cloned()
        .unwrap_or_else(|| UNKNOWN_VIOLATION_KIND.to_string())
}

/// The variant's own fields — the value under `violation_kind`'s key — or an
/// empty map if there is no matching key.
pub fn violation_detail(v: &Value) -> Map<String, Value> {
    v.as_object()
        .and_then(|m| m.get(&violation_kind(v)))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A real `StrategyRow` round-trips: `status` decodes from its lowercase
    /// wire form and `spec` is preserved verbatim as an opaque JSON value.
    #[test]
    fn strategy_row_round_trips_with_lowercase_status_and_opaque_spec() {
        let wire = json!({
            "id": "sma_cross",
            "version": 3,
            "spec": {
                "spec_version": "0.2",
                "id": "sma_cross",
                "name": "SMA Cross",
                "kind": "signal_based"
            },
            "status": "approved",
            "created_at": "2026-07-30T12:00:00Z"
        });

        let row: StrategyRow = serde_json::from_value(wire.clone()).expect("deserializes");
        assert_eq!(row.id, "sma_cross");
        assert_eq!(row.version, 3);
        assert_eq!(row.status, StrategyStatus::Approved);
        assert_eq!(row.created_at, "2026-07-30T12:00:00Z");
        assert_eq!(row.spec["spec_version"], "0.2");
        assert_eq!(row.spec["kind"], "signal_based");

        // Round-trips back through serialization too.
        let re_wire = serde_json::to_value(&row).unwrap();
        assert_eq!(re_wire["status"], "approved");
    }

    /// `spec` is opaque — every field inside it is optional, so an empty
    /// object must still deserialize rather than requiring any particular
    /// spec-version shape.
    #[test]
    fn strategy_row_deserializes_with_an_empty_spec_object() {
        let wire = json!({
            "id": "new_strategy",
            "version": 1,
            "spec": {},
            "status": "candidate",
            "created_at": "2026-07-30T12:00:00Z"
        });

        let row: StrategyRow = serde_json::from_value(wire).expect("deserializes");
        assert_eq!(row.status, StrategyStatus::Candidate);
        assert_eq!(row.spec, json!({}));
    }

    /// `PromotionRow` decodes with `verdict` capitalized, `promotion_id` as
    /// an `i64`, and `report` preserved as opaque JSON.
    #[test]
    fn promotion_row_round_trips_with_capitalized_verdict_and_opaque_report() {
        let wire = json!({
            "promotion_id": 42,
            "id": "sma_cross",
            "version": 3,
            "report": {
                "spec_id": "sma_cross",
                "verdict": "Pass",
                "violations": []
            },
            "verdict": "Pass",
            "created_at": "2026-07-30T12:05:00Z"
        });

        let row: PromotionRow = serde_json::from_value(wire).expect("deserializes");
        assert_eq!(row.promotion_id, 42i64);
        assert_eq!(row.verdict, Verdict::Pass);
        assert_eq!(row.report["spec_id"], "sma_cross");

        let re_wire = serde_json::to_value(&row).unwrap();
        assert_eq!(re_wire["verdict"], "Pass");
    }

    /// Pins `Verdict`'s serialization exactly: serde's default unit-variant
    /// form capitalizes, never lowercases. Asserted directly rather than only
    /// inferred from the `PromotionRow` test above.
    #[test]
    fn verdict_serializes_capitalized() {
        assert_eq!(serde_json::to_value(Verdict::Pass).unwrap(), json!("Pass"));
        assert_eq!(serde_json::to_value(Verdict::Fail).unwrap(), json!("Fail"));
    }

    /// Pins `StrategyStatus`'s serialization exactly: `snake_case`, matching
    /// `db.rs`. All four variants happen to be single words, so this reads
    /// identically to plain lowercase today — the attribute choice only
    /// matters once a multi-word status variant exists, which is exactly why
    /// it must be pinned rather than left to guesswork.
    #[test]
    fn strategy_status_serializes_snake_case() {
        assert_eq!(
            serde_json::to_value(StrategyStatus::Candidate).unwrap(),
            json!("candidate")
        );
        assert_eq!(
            serde_json::to_value(StrategyStatus::Approved).unwrap(),
            json!("approved")
        );
        assert_eq!(
            serde_json::to_value(StrategyStatus::Rejected).unwrap(),
            json!("rejected")
        );
        assert_eq!(
            serde_json::to_value(StrategyStatus::Retired).unwrap(),
            json!("retired")
        );
    }

    /// `violation_kind` returns the sole key of the externally-tagged
    /// object — not a fallback, not empty.
    #[test]
    fn violation_kind_returns_the_sole_object_key() {
        let v = json!({
            "StatedNeqRecomputed": {
                "metric": "sharpe",
                "stated": "2.10",
                "recomputed": "1.04",
                "enforce": true
            }
        });
        assert_eq!(violation_kind(&v), "StatedNeqRecomputed");
    }

    /// `violation_detail` returns the variant's own fields, with decimal
    /// metrics surviving as strings — `"2.10"` must keep its trailing zero,
    /// the guard against a future float round-trip.
    #[test]
    fn violation_detail_returns_the_variants_fields_as_strings() {
        let v = json!({
            "StatedNeqRecomputed": {
                "metric": "sharpe",
                "stated": "2.10",
                "recomputed": "1.04",
                "enforce": true
            }
        });
        let detail = violation_detail(&v);
        assert_eq!(detail["metric"], "sharpe");
        assert_eq!(detail["stated"], "2.10");
        assert_eq!(detail["recomputed"], "1.04");
    }

    /// A violation with no keys at all (`{}`) must not panic — it yields a
    /// stable fallback kind and an empty detail map.
    #[test]
    fn violation_with_no_keys_yields_stable_fallback_without_panicking() {
        let v = json!({});
        let kind = violation_kind(&v);
        assert!(!kind.is_empty());
        // Calling twice must yield the same fallback — "stable".
        assert_eq!(kind, violation_kind(&v));
        assert!(violation_detail(&v).is_empty());
    }

    /// A violation value that isn't even a JSON object (a string, a number,
    /// `null`, or an array) must not panic — `violation_kind` falls through
    /// `.as_object()`'s `None` arm to the same stable fallback as `{}`, and
    /// `violation_detail` to an empty map. Worth testing explicitly: this
    /// decodes data out of an opaque jsonb column that ultimately traces back
    /// to LLM-adjacent report generation, so a shape this malformed is not
    /// hypothetical.
    #[test]
    fn violation_that_is_not_an_object_yields_the_same_fallback_without_panicking() {
        for v in [
            json!("just a string"),
            json!(42),
            json!(null),
            json!(["StatedNeqRecomputed", { "metric": "sharpe" }]),
        ] {
            let kind = violation_kind(&v);
            assert!(!kind.is_empty(), "input {v:?} produced an empty kind");
            assert_eq!(
                kind,
                violation_kind(&json!({})),
                "non-object input {v:?} must fall back to the same kind as `{{}}`"
            );
            assert!(
                violation_detail(&v).is_empty(),
                "input {v:?} produced a non-empty detail"
            );
        }
    }

    /// A malformed violation object with more than one key must not panic —
    /// `violation_kind` returns some single key (see the port-fidelity note
    /// on `violation_kind` itself for exactly which one and why it need not
    /// match React's choice), and `violation_detail` returns that key's
    /// value if it happens to be an object, empty otherwise. Real
    /// `promotion::check::Violation` serializations are always single-key;
    /// this only guards against not panicking on data that violates that
    /// assumption.
    #[test]
    fn violation_with_multiple_keys_yields_some_key_without_panicking() {
        let v = json!({
            "StatedNeqRecomputed": { "metric": "sharpe" },
            "AnotherKeyThatShouldNeverCoexist": { "metric": "drawdown" }
        });
        let kind = violation_kind(&v);
        assert!(
            kind == "StatedNeqRecomputed" || kind == "AnotherKeyThatShouldNeverCoexist",
            "kind {kind:?} must be one of the object's own keys"
        );
        // detail is whichever of the two objects sits under `kind`.
        let detail = violation_detail(&v);
        assert_eq!(detail["metric"], v[kind.as_str()]["metric"]);
    }

    /// An unfamiliar variant name (one this module has never seen) must
    /// still surface as its own kind — the UI must render a violation it
    /// doesn't recognize rather than silently dropping it.
    #[test]
    fn violation_with_an_unfamiliar_variant_name_still_surfaces_that_name() {
        let v = json!({
            "SomeFutureGateAddedLater": {
                "detail": "whatever future fields land here"
            }
        });
        assert_eq!(violation_kind(&v), "SomeFutureGateAddedLater");
        assert_eq!(
            violation_detail(&v)["detail"],
            "whatever future fields land here"
        );
    }

    /// `status_label` maps each of the four statuses to its display string.
    /// F-BL6. Pins the exact relationship between the wire value and the
    /// label — capitalized first letter, otherwise identical — so the
    /// transformation is a stated rule rather than four coincidentally
    /// matching string literals. Fails if either side drifts.
    #[test]
    fn status_label_is_the_wire_value_capitalized() {
        for s in ALL_STATUSES {
            let wire = serde_json::to_value(s).unwrap();
            let wire = wire.as_str().unwrap();
            let label = status_label(s);
            assert_eq!(
                label.to_lowercase(),
                wire,
                "label and wire value must differ only in capitalization"
            );
            assert!(
                label.starts_with(|c: char| c.is_uppercase()),
                "display label {label:?} must be capitalized"
            );
            assert!(
                wire.starts_with(|c: char| c.is_lowercase()),
                "wire value {wire:?} must stay lowercase"
            );
        }
    }

    #[test]
    fn status_label_maps_every_status_to_its_display_string() {
        assert_eq!(status_label(StrategyStatus::Candidate), "Candidate");
        assert_eq!(status_label(StrategyStatus::Approved), "Approved");
        assert_eq!(status_label(StrategyStatus::Rejected), "Rejected");
        assert_eq!(status_label(StrategyStatus::Retired), "Retired");
    }

    /// `ALL_STATUSES` carries all four statuses in the React tab order.
    #[test]
    fn all_statuses_has_all_four_in_the_react_tab_order() {
        assert_eq!(
            ALL_STATUSES,
            [
                StrategyStatus::Candidate,
                StrategyStatus::Approved,
                StrategyStatus::Rejected,
                StrategyStatus::Retired,
            ]
        );
    }

    /// Metrics are decimal strings and render verbatim — `"2.10"` must
    /// deserialize and come back out with its trailing zero intact, the
    /// guard against anyone later introducing a float round-trip.
    #[test]
    fn backtest_summary_metrics_survive_verbatim_with_trailing_zero_intact() {
        let wire = json!({
            "sharpe": "2.10",
            "max_drawdown_pct": "-1.50",
            "total_return_pct": "3.00",
            "num_trades": 12
        });
        let summary: BacktestSummary = serde_json::from_value(wire).expect("deserializes");
        assert_eq!(summary.sharpe.as_deref(), Some("2.10"));
        assert_eq!(summary.max_drawdown_pct.as_deref(), Some("-1.50"));
        assert_eq!(summary.total_return_pct.as_deref(), Some("3.00"));
        assert_eq!(summary.num_trades, Some(12));

        let re_wire = serde_json::to_value(&summary).unwrap();
        assert_eq!(re_wire["sharpe"], "2.10");
    }

    /// Every `BacktestSummary` field is optional — a summary with none of
    /// them present still deserializes.
    #[test]
    fn backtest_summary_deserializes_with_every_field_absent() {
        let summary: BacktestSummary = serde_json::from_value(json!({})).expect("deserializes");
        assert_eq!(summary.sharpe, None);
        assert_eq!(summary.max_drawdown_pct, None);
        assert_eq!(summary.total_return_pct, None);
        assert_eq!(summary.num_trades, None);
    }
}
