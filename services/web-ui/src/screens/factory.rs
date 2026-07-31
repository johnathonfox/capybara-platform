//! The `/factory` screen: a read-only, status-filtered list of every
//! strategy the promotion pipeline has ever registered
//! (`api::strategies`, a proxy to core-api's `GET /strategies?status=`).
//! Each row links to `/factory/:id` (Task 4 — not yet mounted, so the link
//! target is the correct URL even before that route exists).
//!
//! **Strict React parity is the spec for this screen**
//! (`web/src/screens/StrategyFactory.tsx`): a four-way status tab strip
//! defaulting to Approved, and a table of id/version/status/created_at. No
//! pagination, no refresh button, no live updates — the React screen has
//! none of those, so parity means this screen doesn't grow them either.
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
//! **Loading and empty are kept visibly distinct**, reusing
//! `screens::trading::panel_state`/`PanelState` rather than re-deriving the
//! same selection a third time in this crate (`dashboard.rs` and
//! `leaderboard.rs` already draw this same distinction their own ways). This
//! app has shipped the "failed fetch collapses into a look-alike of an
//! empty/zero state" bug before (`docs/BACKLOG.md` B4-BL6) — a fetch
//! failure here gets its own banner (never a raw server error string, per
//! CLAUDE.md's error-handling boundary) *in addition to* the empty-state
//! table row, rather than silently reading as "no strategies".

use dioxus::prelude::*;

use crate::api;
use crate::components::NavHeader;
use crate::factory::types::{status_label, StrategyRow, StrategyStatus, ALL_STATUSES};
use crate::screens::trading::{panel_state, PanelState};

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

#[component]
pub fn StrategyFactory() -> Element {
    // Defaults to Approved — the React screen's default (`useState<...>
    // ("approved")`), and the status an operator is most likely to want to
    // see first: candidates and rejects are still-in-flight/dead ends,
    // approved is what the runtime actually trades.
    let mut status = use_signal(|| StrategyStatus::Approved);

    let rows_res =
        use_resource(
            move || async move { api::strategies(status_wire(status()).to_string()).await },
        );

    let loading = rows_res().is_none();
    let failed = rows_res().is_some_and(|r| r.is_err());
    let rows = rows_res().and_then(|r| r.ok()).unwrap_or_default();
    let state = panel_state(loading, rows.is_empty());

    rsx! {
        div { class: "min-h-screen bg-slate-50",
            NavHeader {}
            div { class: "mx-auto max-w-5xl p-6",
                h1 { class: "mb-1 text-xl font-semibold text-slate-800", "Strategy factory" }
                p { class: "mb-4 text-sm text-slate-500",
                    "Every strategy the promotion pipeline has registered, filtered by status."
                }
                if failed {
                    div {
                        class: "mb-4 rounded-md bg-amber-50 p-3 text-sm text-amber-900",
                        role: "status",
                        "Could not load strategies from the server."
                    }
                }
                div { class: "mb-4 flex gap-1 border-b border-slate-200",
                    // `Retired` is unreachable today (R-BL3): no code path
                    // ever sets it — `Verdict::to_status`
                    // (`services/core-api/src/strategy_registry/db.rs`) maps
                    // only Pass -> Approved and Fail -> Rejected, and nothing
                    // else writes `strategies.status`. The tab is still
                    // ported, deliberately, because the scope here is strict
                    // parity with the four-tab React screen — it will simply
                    // always render an empty table. Don't go hunting for a
                    // missing status-transition bug; there isn't one yet.
                    for s in ALL_STATUSES {
                        button {
                            key: "{status_wire(s)}",
                            r#type: "button",
                            class: tab_class(status() == s),
                            onclick: move |_| status.set(s),
                            "{status_label(s)}"
                        }
                    }
                }
                FactoryTable { rows, state }
            }
        }
    }
}

#[component]
fn FactoryTable(rows: Vec<StrategyRow>, state: PanelState) -> Element {
    rsx! {
        div { class: "overflow-x-auto rounded-md bg-white shadow-sm",
            table { class: "min-w-full divide-y divide-slate-200 text-left text-sm",
                thead { class: "bg-slate-100 text-xs font-semibold uppercase text-slate-500",
                    tr {
                        th { class: "px-4 py-2", "ID" }
                        th { class: "px-4 py-2 text-right", "Version" }
                        th { class: "px-4 py-2", "Status" }
                        th { class: "px-4 py-2", "Created" }
                    }
                }
                tbody { class: "divide-y divide-slate-100",
                    match state {
                        PanelState::Loading => rsx! {
                            tr {
                                td { class: "px-4 py-3 text-slate-400", colspan: "4",
                                    "Loading strategies…"
                                }
                            }
                        },
                        PanelState::Empty => rsx! {
                            tr {
                                td { class: "px-4 py-3 text-slate-400", colspan: "4",
                                    "No strategies at this status."
                                }
                            }
                        },
                        PanelState::HasRows => rsx! {},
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
                                        Link { to: href, class: "text-sky-700 hover:underline", "{row.id}" }
                                    }
                                    td { class: "px-4 py-2 text-right font-mono", "{row.version}" }
                                    td { class: "px-4 py-2",
                                        span {
                                            class: "rounded-full bg-slate-100 px-2 py-0.5 text-xs font-semibold text-slate-700",
                                            "{status_label(row.status)}"
                                        }
                                    }
                                    td { class: "px-4 py-2 text-slate-500", "{row.created_at}" }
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
}
