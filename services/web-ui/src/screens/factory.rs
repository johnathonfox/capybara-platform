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
use crate::components::NavHeader;
use crate::factory::types::{status_label, StrategyRow, StrategyStatus, ALL_STATUSES};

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

    let rows_res =
        use_resource(
            move || async move { api::strategies(status_wire(status()).to_string()).await },
        );

    let loading = rows_res().is_none();
    let failed = rows_res().is_some_and(|r| r.is_err());
    let rows = rows_res().and_then(|r| r.ok()).unwrap_or_default();
    let outcome = fetch_outcome(loading, failed);

    rsx! {
        div { class: "min-h-screen bg-slate-50",
            NavHeader {}
            div { class: "mx-auto max-w-5xl p-6",
                h1 { class: "mb-1 text-xl font-semibold text-slate-800", "Strategy factory" }
                p { class: "mb-4 text-sm text-slate-500",
                    "Every strategy the promotion pipeline has registered, filtered by status."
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
                // Exactly one of these three renders — see `fetch_outcome`'s
                // doc for why `Failed` (and `Loading`) must never sit under
                // or beside a table with its own "No strategies" claim.
                match outcome {
                    FetchOutcome::Loading => rsx! {
                        div {
                            class: "rounded-md bg-white p-4 text-center text-sm text-slate-400 shadow-sm",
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
                        FactoryTable { rows }
                    },
                }
            }
        }
    }
}

#[component]
fn FactoryTable(rows: Vec<StrategyRow>) -> Element {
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
                    if rows.is_empty() {
                        tr {
                            td { class: "px-4 py-3 text-slate-400", colspan: "4",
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
