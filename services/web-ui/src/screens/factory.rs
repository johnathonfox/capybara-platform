//! The `/factory` screen: the operator's way to ask for a strategy (a brief,
//! DECISIONS 22: `components::brief_panel`), then a status-filtered list of
//! every strategy the promotion pipeline has ever registered
//! (`api::strategies`, a proxy to core-api's `GET /strategies?status=`).
//! A brief spends LLM money and registers a version for core-api's gate to
//! judge; it never activates anything.
//! Each row links to `/factory/:id` (Task 4 — not yet mounted, so the link
//! target is the correct URL even before that route exists).
//!
//! **Strict React parity is the spec for this screen**
//! (`web/src/screens/StrategyFactory.tsx`): a four-way status tab strip
//! defaulting to Approved, and a table of id/version/status/created_at. No
//! pagination and no refresh button. One deliberate departure: "Running
//! now" and the table's Active column (gap #31) re-read `GET /strategy-fleet`
//! every 30s, because what is running changes without anyone reloading.
//!
//! **`web/` was deleted in SP5** (this file's own `web/src/...` citations,
//! here and below, point at a tree that no longer exists in the working
//! copy). Its last state — including every file cited in this module — is
//! preserved at commit `be6220a`.
//!
//! **`use_resource`, never `use_server_future`.** This screen is mounted
//! behind `RequireAuth` + `NavHeader`, and stacking a third suspense point
//! on top of theirs hits a Dioxus 0.7.9 fullstack hydration bug (see
//! `crate::auth::RequireAuth`'s doc comment) that leaves the page
//! permanently non-interactive after a fresh load. `use_resource` never
//! suspends. The fetch closure reads the `status` signal *inside* the async
//! block it returns; `dioxus-hooks-0.7.9::use_resource` polls the returned
//! future inside a `ReactiveContext::run_in` on every poll
//! (`use_resource.rs:47-56`), so that read is tracked for the whole future's
//! lifetime, not only before its first `.await` — reading `status()` there
//! is what makes a tab click restart the fetch.
//!
//! **Loading, failed, and empty are three separate, mutually exclusive
//! outcomes for the content area below the tabs** — mirroring the React
//! reference's own three-way ternary exactly (`loading ? <spinner> : error ?
//! <Alert> : <Table>`, `StrategyFactory.tsx:55-58`), via [`fetch_outcome`].
//! An earlier version of this screen rendered the failure banner *and* the
//! table's own "No strategies at this status." row at the same time on a
//! fetch error — a confident, specific negative claim sitting directly under
//! a banner admitting the app couldn't ask. That is the exact shape of
//! `docs/BACKLOG.md` B4-BL6 ("we couldn't ask" rendering identically to
//! "there is nothing"), which this project has already shipped once; caught
//! in review before this task shipped. `fetch_outcome` makes `Failed` (and
//! `Loading`) render *alone*, never underneath a table that has nothing
//! truthful to show — there is exactly one source here (`api::strategies`),
//! unlike `Trading`'s panels (`screens::trading::panel_state`), which merge
//! several sources and can still show good data from the ones that
//! succeeded when one fails.

use dioxus::prelude::*;

use crate::api;
use crate::factory::types::{status_label, StrategyRow, StrategyStatus, TAB_STATUSES};

/// Which tab an arrow/Home/End keypress moves to from `current`, or `None`
/// when the key is not one this pattern handles (so the event is left alone
/// and `prevent_default` is never called on, say, Tab or Enter).
///
/// F-BL1. Pure and separately tested rather than inlined in the `onkeydown`
/// closure, because the wrapping arithmetic is the only part that can be
/// wrong and nothing in this repo can render an rsx tree to check it (T-BL1).
/// Left/Right **wrap**, per the ARIA Authoring Practices tabs pattern.
fn next_tab(key: &Key, current: StrategyStatus) -> Option<StrategyStatus> {
    let n = TAB_STATUSES.len();
    let i = TAB_STATUSES.iter().position(|s| *s == current)?;
    let next = match key {
        Key::ArrowRight => (i + 1) % n,
        Key::ArrowLeft => (i + n - 1) % n,
        Key::Home => 0,
        Key::End => n - 1,
        _ => return None,
    };
    Some(TAB_STATUSES[next])
}

/// The `?status=` wire value `api::strategies` (and, ultimately, core-api's
/// `parse_status`) expects for each status. Hand-matched rather than routed
/// through `serde_json::to_value` so a status added to `StrategyStatus`
/// without a corresponding arm here is a compile error, not a silent
/// mismatch; [`status_wire_matches_the_pinned_serialization`] below cross-
/// checks every arm against `StrategyStatus`'s own `Serialize` impl (already
/// pinned snake_case in `factory::types::strategy_status_serializes_snake_case`)
/// so the two can't quietly drift apart either.
fn status_wire(status: StrategyStatus) -> &'static str {
    match status {
        StrategyStatus::Candidate => "candidate",
        StrategyStatus::Approved => "approved",
        StrategyStatus::Rejected => "rejected",
        StrategyStatus::Retired => "retired",
    }
}

/// Tailwind classes for a status tab, active vs. inactive.
fn tab_class(active: bool) -> &'static str {
    if active {
        "border-b-2 border-slate-800 px-3 py-2 text-sm font-semibold text-slate-800"
    } else {
        "border-b-2 border-transparent px-3 py-2 text-sm font-medium text-slate-500 \
         transition hover:text-slate-700"
    }
}

/// Percent-encodes `id` for use as the trailing path segment of
/// `/factory/{id}`, mirroring React's `encodeURIComponent(r.id)`
/// (`web/src/screens/StrategyFactory.tsx:75`). Strategy ids are opaque
/// strings from an LLM-authored spec's own `id` field
/// (`services/core-api/src/strategy_registry/db.rs::insert_candidate`) with
/// no charset guarantee at this boundary — unlike registry instrument ids
/// (see `api::is_registry_shaped`'s doc, a *different* id namespace with a
/// server-enforced charset) — so this always encodes rather than assuming a
/// safe shape. Encodes every byte outside the RFC 3986 unreserved set;
/// over-encoding a byte that didn't strictly need it is harmless, so this
/// does not try to special-case `!`/`*`/`'`/`(`/`)` the way JS's
/// `encodeURIComponent` does.
pub fn strategy_detail_href(id: &str) -> String {
    let mut out = String::with_capacity(id.len() + "/factory/".len());
    out.push_str("/factory/");
    for byte in id.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// What the content area below the tabs renders. `Loading` and `Failed` each
/// render *alone* — see the module doc for why layering `Failed` over a
/// table with an empty-state row was a real bug (the B4-BL6 shape), not a
/// style choice. `Ready` is the only outcome that reaches [`FactoryTable`];
/// the empty-vs-has-rows distinction *within* a successful fetch is
/// `FactoryTable`'s own concern; `fetch_outcome` never expresses it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FetchOutcome {
    /// `rows_res` has not resolved yet.
    Loading,
    /// `rows_res` resolved to `Err`. Nothing from this fetch is truthful to
    /// show, including "empty" — an empty table would claim a specific,
    /// checked fact ("zero strategies at this status") that was never
    /// actually confirmed.
    Failed,
    /// Resolved to `Ok`, whether or not the resulting `Vec` is empty.
    Ready,
}

/// Selects [`FetchOutcome`] with total precedence — `Loading` beats `Failed`
/// beats `Ready` — the same "pending wins unconditionally" posture
/// `screens::trading::panel_state` already takes, even though `loading` and
/// `failed` can never both be true in practice here (a `use_resource` that
/// has not resolved has no `Result` yet to have failed).
fn fetch_outcome(loading: bool, failed: bool) -> FetchOutcome {
    if loading {
        FetchOutcome::Loading
    } else if failed {
        FetchOutcome::Failed
    } else {
        FetchOutcome::Ready
    }
}

#[component]
pub fn StrategyFactory() -> Element {
    // Defaults to Approved — the React screen's default (`useState<...>
    // ("approved")`), and the status an operator is most likely to want to
    // see first: candidates and rejects are still-in-flight/dead ends,
    // approved is what the runtime actually trades.
    let mut status = use_signal(|| StrategyStatus::Approved);

    // Gap #31: one fleet snapshot feeds the drift banner, "Running now" and
    // the Active column, so the three can never contradict each other. The
    // list re-reads on the same tick, so a version a brief just registered
    // appears without a reload (DECISIONS 22).
    let fleet_tick = crate::components::ui::use_tick(FLEET_REFRESH_MS);
    let rows_res = use_resource(move || async move {
        let _ = fleet_tick();
        api::strategies(status_wire(status()).to_string()).await
    });

    // R-BL6. `use_resource`, never `use_server_future`: every new suspending
    // hook under `RequireAuth` reintroduces the hydration bug that left authed
    // routes permanently non-interactive on a cold load.
    let fleet_res = use_resource(move || async move {
        let _ = fleet_tick();
        api::strategy_fleet().await
    });
    let fleet_view = fleet_res().map(|r| r.map_err(|e| e.to_string()));
    let drift_view = fleet_view
        .clone()
        .map(|r| r.map(|f| api::drift_view_from_fleet(&f)));
    let fleet_now = fleet_view.clone().and_then(|r| r.ok());

    let loading = rows_res().is_none();
    let failed = rows_res().is_some_and(|r| r.is_err());
    let rows = rows_res().and_then(|r| r.ok()).unwrap_or_default();
    let outcome = fetch_outcome(loading, failed);

    rsx! {
        div { class: "min-w-0",
            crate::components::strategy_drift::DriftBanner { view: drift_view }
            div { class: "mx-auto max-w-6xl p-6",
                h1 { class: "mb-1 text-2xl font-bold tracking-tight text-slate-900", "Strategy factory" }
                p { class: "mb-4 text-sm text-slate-500",
                    "Ask the agents for a strategy, and see every strategy the promotion pipeline has registered, filtered by status."
                }
                // DECISIONS 22: briefs. Above the registry list, because a
                // brief's result lands in it.
                crate::components::brief_panel::BriefPanel {}
                crate::components::strategy_fleet::RunningNow { view: fleet_view.clone() }
                // F-BL1. These are real tabs, so they carry tab semantics:
                // `tablist`/`tab`, `aria-selected`, and a roving tabindex with
                // Left/Right/Home/End — the ARIA Authoring Practices pattern
                // that React's MUI `Tabs` provided for free and the port
                // dropped. Without it a screen-reader user hears four
                // unrelated buttons with no indication they form one group or
                // which one is active.
                //
                // Roving tabindex means exactly one tab sits in the Tab order
                // (the selected one) and the arrow keys move between them.
                // That is why `tabindex` is `0` only for the active tab —
                // making them all `0` would restore the "four unrelated
                // buttons" behaviour this exists to fix.
                div {
                    class: "mb-4 flex gap-1 border-b border-slate-200",
                    role: "tablist",
                    aria_label: "strategy status filter",
                    // Three tabs, not four: `Retired` is deliberately absent
                    // (R-BL3) because nothing in this system can produce one.
                    // See `factory::types::TAB_STATUSES` for the decision and
                    // for why the *variant* still exists.
                    for s in TAB_STATUSES {
                        button {
                            key: "{status_wire(s)}",
                            r#type: "button",
                            role: "tab",
                            aria_selected: "{status() == s}",
                            tabindex: if status() == s { "0" } else { "-1" },
                            class: tab_class(status() == s),
                            onclick: move |_| status.set(s),
                            onkeydown: move |evt| {
                                if let Some(next) = next_tab(&evt.key(), s) {
                                    // The arrow keys must not also scroll the
                                    // tab strip or the page.
                                    evt.prevent_default();
                                    status.set(next);
                                }
                            },
                            "{status_label(s)}"
                        }
                    }
                }
                // Exactly one of these three renders — see `fetch_outcome`'s
                // doc for why `Failed` (and `Loading`) must never sit under
                // or beside a table with its own "No strategies" claim.
                match outcome {
                    FetchOutcome::Loading => rsx! {
                        div {
                            class: "rounded-xl border border-slate-200 bg-white p-4 text-center text-sm text-slate-400",
                            "Loading strategies…"
                        }
                    },
                    FetchOutcome::Failed => rsx! {
                        div {
                            class: "rounded-md bg-amber-50 p-3 text-sm text-amber-900",
                            role: "status",
                            "Could not load strategies from the server."
                        }
                    },
                    FetchOutcome::Ready => rsx! {
                        FactoryTable { rows, fleet: fleet_now.clone() }
                    },
                }
            }
        }
    }
}

/// How often the fleet is re-read.
pub const FLEET_REFRESH_MS: u32 = 30_000;

#[component]
fn FactoryTable(rows: Vec<StrategyRow>, fleet: Option<api::FleetView>) -> Element {
    rsx! {
        div { class: "overflow-x-auto rounded-xl border border-slate-200 bg-white",
            table { class: "min-w-full divide-y divide-slate-200 text-left text-sm",
                thead { class: "bg-slate-100 text-xs font-semibold uppercase text-slate-500",
                    tr {
                        th { class: "px-4 py-2", "ID" }
                        th { class: "px-4 py-2 text-right", "Version" }
                        th { class: "px-4 py-2", "Status" }
                        th { class: "px-4 py-2", "Created" }
                        th { class: "px-4 py-2", "Active" }
                    }
                }
                tbody { class: "divide-y divide-slate-100",
                    if rows.is_empty() {
                        tr {
                            td { class: "px-4 py-3 text-slate-400", colspan: "5",
                                "No strategies at this status."
                            }
                        }
                    }
                    // Keyed on `id:version`, not `id` alone: `GET /strategies
                    // ?status=` (`strategy_registry::db::list_by_status`) can
                    // legitimately return two different versions of the same
                    // strategy id both sitting at the same status, so `id`
                    // alone is not a unique key across this row set — the
                    // same reason the React reference keys on
                    // `` `${r.id}:${r.version}` `` rather than `r.id`
                    // (`web/src/screens/StrategyFactory.tsx:73`). Never an
                    // index either way.
                    for row in rows.iter() {
                        {
                            let href = strategy_detail_href(&row.id);
                            rsx! {
                                tr { key: "{row.id}:{row.version}",
                                    td { class: "px-4 py-2",
                                        Link { to: href, class: "text-brand-strong hover:underline", "{row.id}" }
                                    }
                                    td { class: "px-4 py-2 text-right font-mono", "{row.version}" }
                                    td { class: "px-4 py-2",
                                        span {
                                            class: crate::components::ui::chip_class(crate::factory::types::status_tone(row.status)),
                                            "{status_label(row.status)}"
                                        }
                                    }
                                    td { class: "px-4 py-2 text-slate-500", "{row.created_at}" }
                                    td { class: "px-4 py-2",
                                        match crate::components::strategy_fleet::active_cell(fleet.as_ref(), &row.id, row.version) {
                                            crate::components::strategy_fleet::ActiveCell::Active(chips) => rsx! {
                                                for (label , tone) in chips {
                                                    span { key: "{label}", class: "mr-1 {crate::components::ui::chip_class(tone)}", "{label}" }
                                                }
                                            },
                                            crate::components::strategy_fleet::ActiveCell::OtherVersionActive(v) => rsx! {
                                                span { class: "text-xs text-slate-500", "v{v} is active" }
                                            },
                                            crate::components::strategy_fleet::ActiveCell::NotActive => rsx! {
                                                span { class: "text-slate-400", "—" }
                                            },
                                            crate::components::strategy_fleet::ActiveCell::Unknown => rsx! {
                                                span { class: "text-amber-700", title: "Could not check", "?" }
                                            },
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    // The wire vocabulary (four) is deliberately wider than the tab set
    // (three) -- see `factory::types::TAB_STATUSES`.
    use crate::factory::types::ALL_STATUSES;

    use super::*;

    #[test]
    fn status_wire_matches_the_pinned_serialization() {
        // Cross-checks the hand-written match against `StrategyStatus`'s own
        // `Serialize` impl (pinned in
        // `factory::types::strategy_status_serializes_snake_case`) so the two
        // representations of the same four strings can't silently drift.
        for s in ALL_STATUSES {
            let via_serde = serde_json::to_value(s).unwrap();
            assert_eq!(via_serde.as_str().unwrap(), status_wire(s), "status {s:?}");
        }
    }

    #[test]
    fn status_wire_covers_all_four_core_api_recognizes() {
        // Mirrors `api::is_known_status`'s literal set exactly — a fifth
        // status here with no matching literal there (or vice versa) would
        // make every fetch at that status 400.
        let wires: Vec<&str> = ALL_STATUSES.iter().map(|s| status_wire(*s)).collect();
        assert_eq!(wires, ["candidate", "approved", "rejected", "retired"]);
    }

    /// F-BL1. The wrapping arithmetic is the only part of the roving-tabindex
    /// pattern that can silently be wrong — a screen-reader user would notice,
    /// and no other test in this repo can.
    #[test]
    fn arrow_keys_move_between_tabs_and_wrap() {
        use StrategyStatus::*;
        // TAB_STATUSES order: Candidate, Approved, Rejected. `Retired` is not
        // a tab (R-BL3), so the wrap ends at Rejected.
        assert_eq!(next_tab(&Key::ArrowRight, Candidate), Some(Approved));
        assert_eq!(next_tab(&Key::ArrowLeft, Approved), Some(Candidate));
        // Wrap in both directions — the ends must not be dead.
        assert_eq!(next_tab(&Key::ArrowRight, Rejected), Some(Candidate));
        assert_eq!(next_tab(&Key::ArrowLeft, Candidate), Some(Rejected));
        // Home/End jump to the ends regardless of position.
        assert_eq!(next_tab(&Key::Home, Rejected), Some(Candidate));
        assert_eq!(next_tab(&Key::End, Candidate), Some(Rejected));
        // A status that is not a tab has no neighbour -- it must not panic or
        // silently land on one, which `position()` returning None gives us.
        assert_eq!(next_tab(&Key::ArrowRight, Retired), None);
    }

    /// Keys this pattern does not own must return `None`, because the handler
    /// calls `prevent_default` only on `Some` — swallowing Tab would trap
    /// focus in the tab strip, and swallowing Enter would break activation.
    #[test]
    fn unhandled_keys_are_left_alone() {
        assert_eq!(next_tab(&Key::Tab, StrategyStatus::Candidate), None);
        assert_eq!(next_tab(&Key::Enter, StrategyStatus::Candidate), None);
        assert_eq!(next_tab(&Key::ArrowUp, StrategyStatus::Candidate), None);
    }

    /// **R-BL3.** The tab strip must not advertise a lifecycle state the
    /// platform cannot produce.
    ///
    /// Asserted on `TAB_STATUSES`, which the tab loop iterates directly, and
    /// on `next_tab` — the two things that define the strip. **Not** rendered:
    /// `/factory` sits behind `RequireAuth`, so `testing::render_route` only
    /// ever reaches the guard's "Loading…" shell (its `use_resource` cannot
    /// resolve in a test). That limit is recorded in `crate::testing`'s
    /// module doc.
    #[test]
    fn the_tab_strip_offers_no_retired_filter() {
        assert!(
            !TAB_STATUSES.contains(&StrategyStatus::Retired),
            "nothing can produce a retired strategy, so offering the filter \
             teaches an operator a state that does not exist"
        );
        assert_eq!(TAB_STATUSES.len(), 3);
        // ...and it is unreachable by keyboard too, not merely unlisted.
        for key in [Key::ArrowRight, Key::ArrowLeft, Key::Home, Key::End] {
            for from in TAB_STATUSES {
                assert_ne!(
                    next_tab(&key, from),
                    Some(StrategyStatus::Retired),
                    "arrow navigation must not land on a non-tab"
                );
            }
        }
    }

    /// ...but the *variant* stays, because it is core-api's wire vocabulary
    /// and a value `strategies.status` can hold. Deleting it would turn a UI
    /// simplification into a deserialization failure for a row web-ui can
    /// still legally be handed.
    #[test]
    fn a_retired_status_still_parses_and_still_has_a_label() {
        let parsed: StrategyStatus =
            serde_json::from_str(r#""retired""#).expect("the wire value must still parse");
        assert_eq!(parsed, StrategyStatus::Retired);
        assert_eq!(status_label(StrategyStatus::Retired), "Retired");
        assert_eq!(status_wire(StrategyStatus::Retired), "retired");
    }

    #[test]
    fn tab_class_distinguishes_active_from_inactive() {
        assert_ne!(tab_class(true), tab_class(false));
        assert!(tab_class(true).contains("font-semibold"));
    }

    #[test]
    fn strategy_detail_href_leaves_a_plain_slug_untouched() {
        assert_eq!(strategy_detail_href("sma_cross"), "/factory/sma_cross");
        assert_eq!(
            strategy_detail_href("sma-cross.v2"),
            "/factory/sma-cross.v2"
        );
    }

    #[test]
    fn strategy_detail_href_percent_encodes_reserved_and_non_ascii_bytes() {
        // A space and a slash would otherwise be interpreted as path
        // structure; percent-encoding is what keeps `/factory/{id}` a single
        // path segment regardless of what the pipeline wrote into `id`.
        assert_eq!(strategy_detail_href("a b"), "/factory/a%20b");
        assert_eq!(strategy_detail_href("a/b"), "/factory/a%2Fb");
        // Multi-byte UTF-8 (café) encodes byte-by-byte and round-trips as
        // valid percent-encoding, matching `encodeURIComponent`'s behavior
        // on non-ASCII text.
        assert_eq!(strategy_detail_href("café"), "/factory/caf%C3%A9");
    }

    #[test]
    fn strategy_detail_href_handles_the_empty_id() {
        assert_eq!(strategy_detail_href(""), "/factory/");
    }

    #[test]
    fn fetch_outcome_loading_wins_regardless_of_failed() {
        assert_eq!(fetch_outcome(true, false), FetchOutcome::Loading);
        assert_eq!(fetch_outcome(true, true), FetchOutcome::Loading);
    }

    #[test]
    fn fetch_outcome_a_failed_fetch_never_falls_through_to_ready() {
        // The regression this type exists to prevent: a resolved-but-failed
        // fetch must select `Failed`, not `Ready` -- `Ready` is what sends
        // control to `FactoryTable`, whose own empty-state row would then
        // render a specific, false "No strategies at this status." claim
        // underneath (or beside) the failure banner. See the module doc's
        // B4-BL6 reference.
        assert_eq!(fetch_outcome(false, true), FetchOutcome::Failed);
    }

    #[test]
    fn fetch_outcome_is_ready_only_once_settled_and_successful() {
        assert_eq!(fetch_outcome(false, false), FetchOutcome::Ready);
    }
}
