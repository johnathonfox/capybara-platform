//! The `/trading` screen: a positions panel and an orders blotter, both
//! **read-only**.
//!
//! Nothing here places, modifies, cancels, or closes an order. The order
//! ticket is SP3 Branch 3; per-row Close and Cancel-open-orders are Branch 4.
//! The panels are built now so those affordances attach to rows that already
//! show the right numbers.
//!
//! **Data flow:** an HTTP seed (`api::orders`, `api::positions`,
//! `api::ledger_positions`) fetched once per page via SSR, overlaid with live
//! gateway websocket state. Deliberately seeded from HTTP rather than from
//! the websocket snapshot — the snapshot rebuilds an unbounded Redis set with
//! N sequential GETs on every subscribe, and the client re-subscribes on
//! every reconnect.
//!
//! **Re-render isolation is the load-bearing state decision.** Dioxus signals
//! subscribe at whole-signal granularity and quotes tick continuously, so
//! both panels sit behind a `use_memo` whose output (`Vec<BlotterRow>`,
//! `Vec<PositionRow>`) derives `PartialEq`: a quote tick that leaves the
//! orders unchanged produces an equal `Vec` and no re-render. Children take
//! `ReadSignal<T>` and never a writable `Signal`.
//!
//! **Positions show three numbers** (spec finding I3). The ledger column is
//! the one `POST /positions/{id}/close` will act on; broker truth and the
//! gateway's running net sit beside it, and a disagreement is called out
//! rather than resolved. See `crate::trading::positions`.
//!
//! **Two disagreement flags, never collapsed.** `PositionRow` carries
//! `broker_disagrees` (ledger vs. broker truth) and `live_disagrees` (ledger
//! vs. the gateway's live running net) — they mean different things and are
//! rendered as two independent notes plus a row-highlight class
//! ([`position_row_class`]) that never merges them into one signal.
//!
//! **"The broker said nothing" is not "we could not ask the broker."** If
//! `GET /positions` fails, feeding the resulting empty slice straight into
//! `merge_positions` would make every row read `broker_disagrees: true` —
//! the panel would tell the operator the broker disagrees with the entire
//! book, when the true fact is that the fetch itself failed. `broker_unavailable`
//! tracks the fetch outcome separately from the merge result, and
//! [`effective_broker_disagrees`] gates the per-row flag on it so a failed
//! fetch renders as an explicit banner instead of a false wall of
//! disagreement badges.
//!
//! **SSR.** `use_live` is a `#[cfg]`-gated pair of free functions with the
//! same signature, called unconditionally from the component body — the same
//! shape `screens::dashboard` uses, so hook-call order is identical within
//! whichever build compiled.

use dioxus::prelude::*;

use crate::api;
use crate::components::NavHeader;
use crate::screens::dashboard::{status_label, INSTRUMENTS};
use crate::trading::blotter::{merge_orders, BlotterRow};
use crate::trading::positions::{merge_positions, PositionRow};
use crate::ws::protocol::{MarketState, Status};

/// Live gateway connection: real WebSocket on the `web` build, constant
/// "not connected yet" signals on the server build (SSR never opens a
/// browser socket). Both variants call `use_signal`/`use_hook`-based hooks
/// unconditionally, so hook order is stable within whichever build compiled.
#[cfg(feature = "web")]
fn use_live(instruments: Vec<String>) -> (Signal<MarketState>, Signal<Status>) {
    crate::ws::socket::use_gateway(instruments)
}

#[cfg(not(feature = "web"))]
fn use_live(_instruments: Vec<String>) -> (Signal<MarketState>, Signal<Status>) {
    let market = use_signal(MarketState::default);
    let status = use_signal(|| Status::Connecting);
    (market, status)
}

/// A quantity cell. `None` — this source has no row for the instrument —
/// renders as an em dash, which is a different fact from `"0"` ("this source
/// says flat"). Collapsing the two would hide exactly the disagreement the
/// panel exists to surface. The value renders verbatim; money is never
/// reformatted here (CLAUDE.md principle #4).
pub fn qty_cell(value: Option<&str>) -> &str {
    value.unwrap_or("—")
}

/// `None` when `s` is empty, else `Some(s)`. Routes an "empty because
/// unknown/not-yet-filled" money string through [`qty_cell`]'s em-dash
/// convention, rather than the blank cell a bare `Some(s)` would render for
/// the exact same fact — the positions panel already treats an absent value
/// this way, and the orders blotter's `avg_fill_px` column (empty on an
/// unfilled order) must not read as a different, inconsistent "nothing."
pub fn non_empty(s: &str) -> Option<&str> {
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// The warning shown on a row whose ledger and broker figures disagree.
/// Names both sources and says what a Close actually acts on, because the
/// operator's next question is always "so which is it?". Callers must pass
/// the *effective* flag ([`effective_broker_disagrees`]), not the raw
/// `PositionRow::broker_disagrees`, so a failed broker fetch never renders
/// this note.
///
/// **Wording is precise on purpose (Minor 4, final whole-branch review).** A
/// close is not simply "acts on the ledger quantity" — see
/// `core-api/src/submit/close.rs::closeable_side_qty` (lines ~33-49): a long
/// sells `min(ledger_qty, broker qty_available)` (the fee-shave clamp,
/// LESSONS), while a short covers the *full* `abs(ledger_qty)`, unclamped by
/// `qty_available` (a cover is never fee-shaved and never
/// shortability-gated). And the panel's own "Broker qty" column is `GET
/// /positions` `qty` (`PositionView::qty`) — that is broker truth on the
/// held quantity, **not** `qty_available`, which core-api only fetches fresh
/// at close time (`alpaca.rs::position_qty_available`). Saying "the broker
/// figure is shown for comparison" without that distinction would let an
/// operator assume the visible broker qty IS the cap a close would use,
/// which it is not.
pub fn disagreement_note(broker_disagrees: bool) -> Option<&'static str> {
    if broker_disagrees {
        Some(
            "Ledger and broker disagree. A close does not simply act on the ledger \
             quantity: on a long it sells min(ledger qty, broker qty_available); on a \
             short it buys back the full ledger qty, unclamped by qty_available. The \
             \"Broker qty\" column here is the broker's held quantity (GET /positions), \
             not qty_available — a different, more restrictive figure a close checks \
             only at submit time.",
        )
    } else {
        None
    }
}

/// The warning shown on a row whose ledger and the gateway's live running net
/// disagree. A distinct flag and a distinct message from
/// [`disagreement_note`] — the two mean different things (broker truth vs.
/// the gateway's unreconciled Redis net) and collapsing them into one banner
/// would hide which comparison actually failed.
pub fn live_disagreement_note(live_disagrees: bool) -> Option<&'static str> {
    if live_disagrees {
        Some(
            "Ledger and the live gateway net disagree. The gateway's running \
             total has no TTL and is never reconciled; a close still acts on \
             the ledger quantity.",
        )
    } else {
        None
    }
}

/// Whether a row's broker-disagreement flag should actually be trusted this
/// render. `PositionRow::broker_disagrees` is computed purely from whatever
/// `broker` slice the merge was given — it cannot tell "the broker reported
/// nothing for this instrument" from "the seed fetch failed and we passed an
/// empty slice". `broker_unavailable` carries that distinction in from the
/// call site; when it's true, every row's raw flag is suppressed here rather
/// than rendered as a false wall of disagreement badges.
pub fn effective_broker_disagrees(row_broker_disagrees: bool, broker_unavailable: bool) -> bool {
    row_broker_disagrees && !broker_unavailable
}

/// What a panel's empty-body row should say: still loading, genuinely empty,
/// or filled with rows the caller renders itself.
///
/// **Why this exists (IMPORTANT finding, final whole-branch review).** Before
/// this type, both panels collapsed a pending seed resource straight into
/// `rows.is_empty()`, via `unwrap_or_default()` on the not-yet-resolved
/// `Option`. That reads to an operator as "flat" when the true fact is "not
/// loaded yet" — a window that did not exist before this branch, because the
/// seed used to arrive fully resolved in the SSR HTML. `dashboard.rs` and
/// `leaderboard.rs` already distinguish "resource not yet `Some`" from
/// "resolved to an empty/absent result"; this gives `/trading`'s two panels
/// the same distinction, as a pure, unit-tested selection so the render body
/// only has to match on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelState {
    /// The panel's own resource(s) have not resolved yet — render a loading
    /// indicator, never the empty-book text.
    Loading,
    /// Resolved, and the resulting row set is genuinely empty.
    Empty,
    /// Resolved with at least one row; the caller renders the row list.
    HasRows,
}

/// Selects a panel's state from whether its own resource(s) have resolved
/// (`loading`) and whether the resulting row set is empty. `loading` must be
/// computed only from the resource(s) that specific panel depends on — the
/// positions panel (ledger + broker) must not be held pending by the orders
/// fetch, and vice versa, since each panel has its own resource.
pub fn panel_state(loading: bool, rows_is_empty: bool) -> PanelState {
    if loading {
        PanelState::Loading
    } else if rows_is_empty {
        PanelState::Empty
    } else {
        PanelState::HasRows
    }
}

/// Row background class combining both disagreement signals without
/// collapsing them into one indicator. A trustworthy broker disagreement
/// takes visual priority (it means broker truth itself conflicts with the
/// ledger); a live-only disagreement gets a distinct color so a row that only
/// disagrees with the gateway's unreconciled net is never mistaken for one
/// the broker itself disputes. Both cases still get their own text note in
/// addition to this class — the class is a scan aid, not the only signal.
pub fn position_row_class(broker_disagrees_effective: bool, live_disagrees: bool) -> &'static str {
    if broker_disagrees_effective {
        "bg-amber-50"
    } else if live_disagrees {
        "bg-sky-50"
    } else {
        ""
    }
}

#[component]
pub fn Trading() -> Element {
    let instruments: Vec<String> = INSTRUMENTS.iter().map(|s| s.to_string()).collect();
    let (market, status) = use_live(instruments);

    // `use_resource`, not `use_server_future`, for all three: this screen is
    // mounted behind `RequireAuth` + `NavHeader`, and stacking these on top
    // of theirs (five suspense points total on this route) hits a Dioxus
    // 0.7.9 fullstack hydration bug (see `crate::auth::RequireAuth`'s doc
    // comment) that leaves the page permanently non-interactive after a
    // fresh load. `use_resource` never suspends, so each panel fills in
    // after hydration instead of reusing an SSR-computed value.
    let orders_res = use_resource(api::orders);
    let positions_res = use_resource(api::positions);
    let ledger_res = use_resource(api::ledger_positions);

    // Both panels read these memos, never `market()` directly: quotes tick
    // continuously and a whole-signal read in a leaf table is a re-render
    // storm. `Vec<BlotterRow>`/`Vec<PositionRow>` derive `PartialEq`, so an
    // unchanged result short-circuits the child.
    let blotter_rows = use_memo(move || {
        let seed = orders_res().and_then(|r| r.ok()).unwrap_or_default();
        merge_orders(&seed, &market().orders)
    });

    let position_rows = use_memo(move || {
        let ledger = ledger_res().and_then(|r| r.ok()).unwrap_or_default();
        let broker = positions_res().and_then(|r| r.ok()).unwrap_or_default();
        merge_positions(&ledger, &broker, &market().positions)
    });

    // "The broker said nothing" and "we could not ask the broker" must not
    // collapse: if `GET /positions` fails, `position_rows` above still feeds
    // an empty slice into `merge_positions` (the merge itself has no way to
    // represent "unknown"), which would otherwise make every row read
    // `broker_disagrees: true`. Tracking the fetch outcome here, separately
    // from the merge result, is what lets the render gate the per-row flag
    // instead of trusting it blindly.
    let broker_unavailable = use_memo(move || positions_res().is_some_and(|r| r.is_err()));

    // Per-panel loading gates (IMPORTANT finding, final whole-branch
    // review): each is derived only from the resource(s) its own panel
    // depends on, so a panel whose data has already arrived is never held
    // back by one that has not. Fed into `panel_state` so the render body
    // can tell "not loaded yet" apart from "loaded and genuinely empty".
    let positions_loading = use_memo(move || ledger_res().is_none() || positions_res().is_none());
    let orders_loading = use_memo(move || orders_res().is_none());

    // A failed seed is surfaced, never swallowed: the panels still render
    // from live state, but the operator has to know they are incomplete.
    let seed_failed = use_memo(move || {
        orders_res().is_some_and(|r| r.is_err())
            || positions_res().is_some_and(|r| r.is_err())
            || ledger_res().is_some_and(|r| r.is_err())
    });

    // IMPORTANT 1 (final whole-branch review): the gateway could not fully
    // read the order/position book from Redis for the most recent snapshot,
    // so `market().orders`/`market().positions` may be missing rows that are
    // actually live. `fold` already refuses to wipe existing rows on a
    // partial snapshot (see `ws::protocol::fold`); this banner is the other
    // half — the operator must be told the book might be incomplete, not
    // just silently protected from losing rows they can no longer see.
    let live_partial = use_memo(move || market().partial);

    let (label, badge_class) = status_label(status());

    rsx! {
        div { class: "min-h-screen bg-slate-50",
            NavHeader {}
            div { class: "mx-auto max-w-6xl p-6",
                div { class: "mb-4 flex items-center gap-3",
                    h1 { class: "text-xl font-semibold text-slate-800", "Trading" }
                    span { class: "rounded-full px-3 py-1 text-xs font-semibold {badge_class}", "{label}" }
                    span { class: "rounded bg-slate-200 px-2 py-0.5 text-xs font-semibold text-slate-700",
                        "READ ONLY"
                    }
                }
                if seed_failed() {
                    div {
                        class: "mb-4 rounded-md bg-amber-50 p-3 text-sm text-amber-900",
                        role: "status",
                        "Could not load the order/position history from the server. \
                         Showing live data only — this view may be incomplete."
                    }
                }
                if broker_unavailable() {
                    div {
                        class: "mb-4 rounded-md bg-amber-50 p-3 text-sm text-amber-900",
                        role: "status",
                        "Could not reach the broker for position truth. Ledger and \
                         live-gateway numbers are still shown below, but ledger/broker \
                         disagreement flags are suppressed until the broker can be \
                         reached again — an unmarked row does not mean the broker agrees."
                    }
                }
                if live_partial() {
                    div {
                        class: "mb-4 rounded-md bg-amber-50 p-3 text-sm text-amber-900",
                        role: "status",
                        "Order state may be incomplete: the live gateway could not fully \
                         read the order/position book on its last snapshot. Rows already \
                         on screen are kept, but a row placed elsewhere may be missing \
                         until the next successful snapshot."
                    }
                }
                PositionsPanel {
                    rows: ReadSignal::from(position_rows),
                    broker_unavailable: ReadSignal::from(broker_unavailable),
                    loading: ReadSignal::from(positions_loading),
                }
                div { class: "mt-6",
                    OrdersBlotter {
                        rows: ReadSignal::from(blotter_rows),
                        loading: ReadSignal::from(orders_loading),
                    }
                }
            }
        }
    }
}

/// Account-wide positions. Single-operator platform: these are account-level
/// broker facts, not this user's slice of them (CLAUDE.md principle #9).
#[component]
fn PositionsPanel(
    rows: ReadSignal<Vec<PositionRow>>,
    broker_unavailable: ReadSignal<bool>,
    loading: ReadSignal<bool>,
) -> Element {
    let rows = rows();
    let broker_unavailable = broker_unavailable();
    let state = panel_state(loading(), rows.is_empty());
    rsx! {
        div {
            h2 { class: "mb-2 text-sm font-semibold text-slate-600",
                "Positions — account-wide"
            }
            div { class: "overflow-x-auto rounded-md bg-white shadow-sm",
                table { class: "min-w-full divide-y divide-slate-200 text-left text-sm",
                    thead { class: "bg-slate-100 text-xs font-semibold uppercase text-slate-500",
                        tr {
                            th { class: "px-4 py-2", "Instrument" }
                            th { class: "px-4 py-2", title: "The quantity a close would act on",
                                "Ledger qty"
                            }
                            th { class: "px-4 py-2", "Broker qty" }
                            th { class: "px-4 py-2", "Live qty" }
                            th { class: "px-4 py-2", "Avg price" }
                        }
                    }
                    tbody { class: "divide-y divide-slate-100",
                        match state {
                            PanelState::Loading => rsx! {
                                tr {
                                    td { class: "px-4 py-3 text-slate-400", colspan: "5",
                                        "Loading positions…"
                                    }
                                }
                            },
                            PanelState::Empty => rsx! {
                                tr {
                                    td { class: "px-4 py-3 text-slate-400", colspan: "5",
                                        "No open positions."
                                    }
                                }
                            },
                            PanelState::HasRows => rsx! {},
                        }
                        for row in rows.iter() {
                            {
                                let broker_disagrees_effective =
                                    effective_broker_disagrees(row.broker_disagrees, broker_unavailable);
                                let row_class =
                                    position_row_class(broker_disagrees_effective, row.live_disagrees);
                                rsx! {
                                    tr { key: "{row.instrument_id}", class: row_class,
                                        td { class: "px-4 py-2 font-mono", "{row.instrument_id}" }
                                        td { class: "px-4 py-2 font-mono font-semibold", "{row.ledger_qty}" }
                                        td { class: "px-4 py-2 font-mono", "{qty_cell(row.broker_qty.as_deref())}" }
                                        td { class: "px-4 py-2 font-mono", "{qty_cell(row.live_qty.as_deref())}" }
                                        td { class: "px-4 py-2 font-mono", "{qty_cell(row.avg_price.as_deref())}" }
                                    }
                                    if let Some(note) = disagreement_note(broker_disagrees_effective) {
                                        tr { key: "{row.instrument_id}-broker-note",
                                            td { class: "px-4 pb-2 text-xs text-amber-900", colspan: "5",
                                                "{note}"
                                            }
                                        }
                                    }
                                    if let Some(note) = live_disagreement_note(row.live_disagrees) {
                                        tr { key: "{row.instrument_id}-live-note",
                                            td { class: "px-4 pb-2 text-xs text-sky-900", colspan: "5",
                                                "{note}"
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
}

/// The orders blotter. Rows are keyed on `order_id`, never an index.
#[component]
fn OrdersBlotter(rows: ReadSignal<Vec<BlotterRow>>, loading: ReadSignal<bool>) -> Element {
    let rows = rows();
    let state = panel_state(loading(), rows.is_empty());
    rsx! {
        div {
            h2 { class: "mb-2 text-sm font-semibold text-slate-600",
                "Orders — account-wide, most recent first"
            }
            div { class: "overflow-x-auto rounded-md bg-white shadow-sm",
                table { class: "min-w-full divide-y divide-slate-200 text-left text-sm",
                    thead { class: "bg-slate-100 text-xs font-semibold uppercase text-slate-500",
                        tr {
                            th { class: "px-4 py-2", "Instrument" }
                            th { class: "px-4 py-2", "Side" }
                            th { class: "px-4 py-2", "Status" }
                            th { class: "px-4 py-2", "Qty" }
                            th { class: "px-4 py-2", "Filled" }
                            th { class: "px-4 py-2", "Avg fill" }
                            th { class: "px-4 py-2", "Order id" }
                        }
                    }
                    tbody { class: "divide-y divide-slate-100",
                        match state {
                            PanelState::Loading => rsx! {
                                tr {
                                    td { class: "px-4 py-3 text-slate-400", colspan: "7",
                                        "Loading orders…"
                                    }
                                }
                            },
                            PanelState::Empty => rsx! {
                                tr {
                                    td { class: "px-4 py-3 text-slate-400", colspan: "7",
                                        "No orders."
                                    }
                                }
                            },
                            PanelState::HasRows => rsx! {},
                        }
                        for row in rows.iter() {
                            {
                                let avg_fill_px = qty_cell(non_empty(&row.avg_fill_px));
                                rsx! {
                                    tr { key: "{row.order_id}",
                                        td { class: "px-4 py-2 font-mono", "{row.instrument_id}" }
                                        td { class: "px-4 py-2", "{row.side}" }
                                        td { class: "px-4 py-2", "{row.status}" }
                                        td { class: "px-4 py-2 font-mono", "{row.qty}" }
                                        td { class: "px-4 py-2 font-mono", "{row.filled_qty}" }
                                        td { class: "px-4 py-2 font-mono", "{avg_fill_px}" }
                                        td { class: "px-4 py-2 font-mono text-xs text-slate-500", "{row.order_id}" }
                                    }
                                    if !row.reason.is_empty() {
                                        tr { key: "{row.order_id}-reason",
                                            td { class: "px-4 pb-2 text-xs text-red-700", colspan: "7",
                                                // A text node, never dangerous_inner_html.
                                                "{row.reason}"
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_absent_quantity_renders_as_an_em_dash_not_as_zero() {
        // "—" means "this source has no row". "0" means "this source says
        // flat". Collapsing them would hide a broker/ledger disagreement.
        assert_eq!(qty_cell(None), "—");
        assert_eq!(qty_cell(Some("0")), "0");
        assert_eq!(qty_cell(Some("10.00")), "10.00");
        // Verbatim: never reformatted, never rounded.
        assert_eq!(qty_cell(Some("0.00010000")), "0.00010000");
    }

    #[test]
    fn non_empty_routes_a_blank_string_through_the_em_dash_convention() {
        // Minor 3 (final whole-branch review): an unfilled order's
        // `avg_fill_px` is "", which must render exactly like the positions
        // panel's "no value" convention, not as a blank cell.
        assert_eq!(qty_cell(non_empty("")), "—");
        assert_eq!(qty_cell(non_empty("100.26")), "100.26");
        // Verbatim: never reformatted, never rounded.
        assert_eq!(qty_cell(non_empty("0.00010000")), "0.00010000");
    }

    #[test]
    fn an_agreeing_row_has_no_disagreement_note() {
        assert_eq!(disagreement_note(false), None);
    }

    #[test]
    fn a_disagreeing_row_names_which_number_close_would_use() {
        let note = disagreement_note(true).expect("a note");
        assert!(
            note.contains("ledger"),
            "the note must name the ledger: {note}"
        );
        assert!(
            note.contains("broker"),
            "the note must name the broker: {note}"
        );
    }

    #[test]
    fn the_disagreement_note_does_not_overclaim_ledger_qty_is_the_whole_story() {
        // Minor 4 (final whole-branch review): the old wording said "A close
        // acts on the ledger quantity", full stop. That is not what
        // `close.rs::closeable_side_qty` does: a long is capped by broker
        // `qty_available`, and a short is unclamped. The note must name
        // `qty_available` and must not claim the visible "Broker qty" column
        // (`GET /positions` qty) is that figure.
        let note = disagreement_note(true).expect("a note");
        assert!(
            note.contains("qty_available"),
            "the note must name qty_available, the actual cap on a long close: {note}"
        );
        assert!(
            !note.contains("shown for comparison"),
            "must not imply the broker qty column is a neutral display-only figure \
             indistinguishable from the close cap: {note}"
        );
    }

    #[test]
    fn an_agreeing_live_row_has_no_live_disagreement_note() {
        assert_eq!(live_disagreement_note(false), None);
    }

    #[test]
    fn a_live_disagreeing_row_names_the_ledger_and_the_live_gateway_net() {
        let note = live_disagreement_note(true).expect("a note");
        assert!(note.contains("ledger"), "must name the ledger: {note}");
        assert!(note.contains("live"), "must name the live net: {note}");
    }

    #[test]
    fn the_two_disagreement_notes_are_distinct_text() {
        // Requirement carried from Task 7's review: broker_disagrees and
        // live_disagrees mean different things and must not read the same.
        assert_ne!(
            disagreement_note(true).unwrap(),
            live_disagreement_note(true).unwrap()
        );
    }

    #[test]
    fn a_failed_broker_fetch_suppresses_the_raw_broker_disagreement_flag() {
        // The bug this exists to prevent: an empty broker slice from a
        // failed GET /positions makes merge_positions set broker_disagrees
        // on every row. That must not survive to the render as "the broker
        // disagrees" — it must read as "we don't know".
        assert!(!effective_broker_disagrees(true, true));
        assert!(effective_broker_disagrees(true, false));
        assert!(!effective_broker_disagrees(false, true));
        assert!(!effective_broker_disagrees(false, false));
    }

    #[test]
    fn position_row_class_never_collapses_the_two_disagreement_kinds() {
        // Each combination gets a distinguishable outcome; a broker
        // disagreement (once trustworthy) takes visual priority, but a
        // live-only disagreement still gets its own class, not "" and not
        // the broker's class.
        let broker_only = position_row_class(true, false);
        let live_only = position_row_class(false, true);
        let neither = position_row_class(false, false);
        let both = position_row_class(true, true);

        assert_ne!(broker_only, "");
        assert_ne!(live_only, "");
        assert_eq!(neither, "");
        assert_ne!(broker_only, live_only);
        assert_eq!(
            both, broker_only,
            "a trustworthy broker disagreement takes priority"
        );
    }

    #[test]
    fn panel_state_reports_loading_while_pending_regardless_of_row_count() {
        // Pending must win even if the (default-empty) row set looks empty
        // for an unrelated reason — a still-loading resource must never be
        // read as "resolved and flat".
        assert_eq!(panel_state(true, true), PanelState::Loading);
        assert_eq!(panel_state(true, false), PanelState::Loading);
    }

    #[test]
    fn panel_state_reports_empty_only_once_resolved_with_no_rows() {
        // "No open positions."/"No orders." must only ever be shown once the
        // resource has actually resolved to an empty result.
        assert_eq!(panel_state(false, true), PanelState::Empty);
    }

    #[test]
    fn panel_state_reports_has_rows_once_resolved_with_rows() {
        assert_eq!(panel_state(false, false), PanelState::HasRows);
    }

    #[test]
    fn a_suppressed_broker_disagreement_still_allows_the_live_class_through() {
        // When the broker fetch failed but the live gateway net genuinely
        // disagrees with the ledger, that fact must still surface.
        let broker_disagrees_effective = effective_broker_disagrees(true, true);
        assert!(!broker_disagrees_effective);
        assert_eq!(
            position_row_class(broker_disagrees_effective, true),
            position_row_class(false, true),
            "a suppressed broker flag must not also hide a real live disagreement"
        );
    }
}
