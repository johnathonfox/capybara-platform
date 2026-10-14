//! The positions panel: the account-wide positions table plus SP3 Branch 4's
//! per-row **Close** and **Cancel-open-orders** affordances.
//!
//! Moved out of `crate::screens::trading` when the actions landed — that file
//! was already 1008 lines and the confirm flow would have pushed it past the
//! point one reviewer can hold in context.
//!
//! **Arm, then confirm, inline.** Not an overlay: an overlay detaches the
//! confirmation from the row it acts on, and a re-sort underneath it would
//! leave the operator confirming against a position they are no longer looking
//! at. The armed row is a single panel-owned `ActionPhase`
//! (`crate::trading::action`), so only one row is ever armed and the confirm
//! renders only on the row whose instrument matches.
//!
//! **The idempotency key is NOT part of that single armed row.** It lives in
//! `crate::trading::live_keys`, beside the phase in `ActionState`, keyed by
//! `(instrument_id, action)` and persisted. That split is what makes the
//! "Retry (same key)" control below survive an arm on another row, the other
//! action, a disarm, or a reload (B4-BL1..B4-BL3) — and it is why a key that
//! is still outstanding after its row has left the table is surfaced by
//! `crate::components::unresolved_keys`, a banner outside this table
//! entirely, rather than disappearing with the row (B4-BL4).
//!
//! **The confirm quotes the ledger quantity** — the number
//! `POST /positions/{id}/close` actually acts on (spec finding I3), snapshotted
//! at arm time. If the live figure moves afterwards the panel says so rather
//! than quietly showing two numbers.
//!
//! **A settled row whose fate is unknown grows a "Retry (same key)" control**
//! (whole-branch review, finding C1). Without it the only way to act again
//! after a 502 was a fresh Close, and core-api's
//! `ON CONFLICT (client_order_id) DO NOTHING` dedup could never fire. The
//! retry replays `crate::trading::action`'s stored snapshot through the same
//! `on_confirm` handler and therefore the same key; the staleness guard still
//! applies, so a moved ledger quantity **disables** it — with the same note the
//! confirm row shows — rather than leaving a live-looking button that
//! `action::begin` would silently refuse. The way forward from there is the
//! row's own Close, which `action::arm` carries the stored key into: a refusal
//! never destroys a key the broker may already be holding, so the retry
//! control and the carry-over survive one (finding B4-C1).
//!
//! **`stale_arm_note` tells the operator to "arm it again", and that
//! instruction has to be safe to follow.** It renders on an *armed* row too —
//! a fill moves the ledger under a row that was itself armed by carrying a key
//! over from an ambiguous close — and the row's Close button stays live
//! underneath it. `action::arm` therefore sources its carry-over from the key
//! store, not from `retryable()` (which sees only `Settled`); reading the
//! narrower one made this note walk the operator into minting a second key,
//! B4-C1's third door.

use std::str::FromStr;

use dioxus::prelude::*;
use rust_decimal::Decimal;

use crate::screens::trading::{panel_state, qty_cell, PanelState};
use crate::trading::action::{ActionOutcome, ActionPhase, ActionState, Armed, RowAction};
use crate::trading::positions::PositionRow;

/// What core-api will send for a Close, by asset class and the US equity
/// session phase (`GET /market/session`'s `phase`), mirroring
/// `core-api/src/submit/http.rs::close_position`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CloseShape {
    /// Crypto at any hour, an equity in the regular session.
    Market,
    /// An equity before or after the regular session: a limit through the
    /// touch, or a refusal with nothing sent when there is no reliable quote.
    ExtendedLimit,
    /// An equity with no session at all (overnight, weekends, holidays): a
    /// market order that waits for the next regular open.
    QueuedForOpen,
    /// The session is still being read, could not be read, or the phase it
    /// reported has ended.
    Unknown,
}

/// The US equity session a Close's confirm describes, as `GET /market/session`
/// last answered it: the phase, and when the server said that phase ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseSession {
    /// `pre_market`, `regular`, `after_hours` or `closed`.
    pub phase: String,
    /// When `phase` ends, if the server knows.
    pub phase_until_ns: Option<i64>,
}

/// The phase a Close's confirm may describe at `now_ns`: none once the phase
/// the server reported has ended. Checked when the confirm is built, not when
/// the answer arrived: an answer read at 15:59 says "regular" until a re-read,
/// and a confirm built at 16:01 must not repeat it.
pub(crate) fn current_phase(session: Option<&CloseSession>, now_ns: i64) -> Option<&str> {
    session
        .filter(|s| s.phase_until_ns.is_none_or(|until| now_ns < until))
        .map(|s| s.phase.as_str())
}

/// Whether a registry id is crypto, which has no session.
fn is_crypto_id(id: &str) -> bool {
    crate::order::ticket::resolve_choice(&crate::order::ticket::instrument_choices(), id)
        .is_some_and(|c| c.asset_class == contracts::registry::AssetClass::Crypto)
}

pub(crate) fn close_shape(is_crypto: bool, phase: Option<&str>) -> CloseShape {
    if is_crypto {
        return CloseShape::Market;
    }
    match phase {
        Some("regular") => CloseShape::Market,
        Some("pre_market" | "after_hours") => CloseShape::ExtendedLimit,
        Some("closed") => CloseShape::QueuedForOpen,
        _ => CloseShape::Unknown,
    }
}

/// The confirmation sentence for a Close, naming the instrument, the ledger
/// quantity the server will act on, **which side that means**, and what kind
/// of order it will be in this session ([`CloseShape`]).
///
/// A short closes by BUYING and a long by SELLING
/// (`core-api/src/submit/close.rs::closeable_side_qty`); an operator reading
/// "close -5" should not have to derive that. When the quantity cannot be
/// parsed we name no side at all rather than guess — a wrong side in a
/// confirmation dialog is worse than an unspecific one.
///
/// It used to say "market" in every session (operator, 2026-10-12: "we don't
/// really want market orders"): after hours the close is a limit, and
/// overnight a market order that waits for the open, and neither was said.
pub(crate) fn close_confirm_copy(
    instrument_id: &str,
    ledger_qty: &str,
    shape: CloseShape,
) -> String {
    let side = match Decimal::from_str(ledger_qty.trim()) {
        Ok(q) if q > Decimal::ZERO => Some("sell"),
        Ok(q) if q < Decimal::ZERO => Some("buy"),
        // Zero is not closeable at all; core-api answers 409. Unparseable is
        // unknown. Neither names a side.
        _ => None,
    };
    let Some(side) = side else {
        return format!(
            "Close {instrument_id}: the ledger position reads {ledger_qty}, which names no \
             closeable side. The server will answer with what it can do."
        );
    };
    let touch = if side == "sell" { "bid" } else { "ask" };
    let what = match shape {
        CloseShape::Market => format!("market {side} against the ledger position of {ledger_qty}."),
        CloseShape::ExtendedLimit => format!(
            "{side} against the ledger position of {ledger_qty}, as an extended-hours limit \
             priced just through the {touch}: the market is outside its regular session. If \
             there is no reliable quote the server refuses it and sends nothing."
        ),
        CloseShape::QueuedForOpen => format!(
            "market {side} against the ledger position of {ledger_qty}. The market is closed, \
             so it waits for the next regular open and fills at whatever price that is."
        ),
        CloseShape::Unknown => format!(
            "{side} against the ledger position of {ledger_qty}: at market in the regular \
             session, as an extended-hours limit before or after it, and at the next open \
             while the market is closed (the current session is unknown: still being read, \
             unreadable, or just ended)."
        ),
    };
    format!("Close {instrument_id}: {what} This places a real order, account-wide.")
}

/// A note when the live ledger figure has moved since the row was armed.
/// `None` when they agree — compared as `Decimal`, so `"10"` and `"10.00"` are
/// the same position.
pub(crate) fn stale_arm_note(armed_qty: &str, live_qty: &str) -> Option<String> {
    let same = match (
        Decimal::from_str(armed_qty.trim()),
        Decimal::from_str(live_qty.trim()),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => armed_qty == live_qty,
    };
    if same {
        None
    } else {
        Some(format!(
            "The ledger quantity changed from {armed_qty} to {live_qty} since you armed this row. \
             Confirming is disabled — arm it again to act on the new figure."
        ))
    }
}

/// A short label and an operator-facing detail for a settled action. The detail
/// is always a fixed string this app chose; no server message reaches it.
/// Tailwind classes for a settled outcome's row, keyed off the variant.
///
/// B4-BL8. Every outcome used to render in one `text-xs text-slate-700`, so
/// "succeeded with a note" and "failed" were distinguishable only by reading
/// the label prefix. At a glance they were identical, which is the opposite of
/// what a settled *order* row should do.
///
/// Derived from the variant rather than passed in at the call site, so a new
/// variant cannot render as an unstyled default — the match is exhaustive and
/// adding one is a compile error. Colours reuse the codebase's existing
/// emerald/amber/red vocabulary (`screens::admin_panic`,
/// `components::order_ticket`), and are paired with the label difference from
/// [`outcome_copy`] rather than carrying the meaning on colour alone.
pub(crate) fn outcome_class(outcome: &ActionOutcome) -> &'static str {
    match outcome {
        ActionOutcome::Done { .. } => "bg-emerald-50 text-emerald-900",
        ActionOutcome::Attention { .. } => "bg-amber-50 text-amber-900",
        ActionOutcome::Failed { .. } => "bg-red-50 text-red-900",
        // Nothing was sent. Not a failure at the broker, but the operator must
        // not read it as a success either — its own neutral treatment, matching
        // the way `outcome_copy` refuses to label it "Failed".
        ActionOutcome::Refused { .. } => "bg-slate-100 text-slate-800",
    }
}

pub(crate) fn outcome_copy(outcome: &ActionOutcome) -> (String, String) {
    match outcome {
        // `Done` may still carry a plain fact (a cancel's count). It is never
        // prefixed "Needs attention" -- doing that to the one unambiguous
        // success in either mapper trains the operator to ignore the label on
        // the outcomes that do need reading (whole-branch review, M2).
        ActionOutcome::Done { detail } => ("Done".to_string(), detail.clone()),
        ActionOutcome::Attention { code, detail } => {
            (format!("Needs attention ({code})"), detail.clone())
        }
        ActionOutcome::Failed { code, detail, .. } => (format!("Failed ({code})"), detail.clone()),
        // Its own label, not "Failed" and not "Needs attention". Nothing was
        // sent, and an operator reading this needs to know that before they
        // read anything else -- it is the difference between "your close may
        // be resting at the broker" and "your close never happened".
        ActionOutcome::Refused { code, detail } => {
            (format!("Nothing sent ({code})"), detail.clone())
        }
    }
}

/// The label on a settled-and-retryable row's retry control.
///
/// A Close carries an idempotency key, and the label says so — that is the
/// only reason an operator can know why retrying after a 502 is safe. A
/// cancel-open-orders carries no key (it places no order), so claiming one
/// would be a lie; it is simply replayable.
pub(crate) fn retry_label(armed: &Armed) -> &'static str {
    match armed.action {
        RowAction::Close => "Retry (same key)",
        RowAction::CancelOrders => "Retry",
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

/// Account-wide positions. Single-operator platform: these are account-level
/// broker facts, not this user's slice of them (CLAUDE.md principle #9).
/// The table's column count, for every full-width row (notes, the Close
/// confirm, outcomes). One constant, so a new column cannot leave a confirm
/// row spanning part of the table.
pub const COLS: &str = "10";

/// The "Mkt value" cell: `(text, class, title)`. The broker's own figure,
/// never recomputed; "unknown" when the broker could not be read, "—" when
/// it does not hold the instrument or omitted the figure.
pub fn market_value_cell(
    row: &PositionRow,
    broker_unavailable: bool,
) -> (String, &'static str, String) {
    if broker_unavailable {
        return (
            "unknown".into(),
            "px-4 py-2 font-mono text-amber-700",
            "The broker could not be read.".into(),
        );
    }
    if row.broker_qty.is_none() {
        return (
            "—".into(),
            "px-4 py-2 font-mono text-slate-400",
            "Not held at the broker.".into(),
        );
    }
    match row.market_value.as_deref() {
        Some(raw) => {
            let text = crate::components::account_panel::parse_money(raw)
                .map(crate::components::shell::format_balance)
                .unwrap_or_else(|| raw.to_string());
            let at = row
                .current_price
                .as_deref()
                .map(|p| format!(" at current_price {p}"))
                .unwrap_or_default();
            (
                text,
                "px-4 py-2 font-mono",
                format!("market_value {raw}{at} (broker)"),
            )
        }
        None => (
            "—".into(),
            "px-4 py-2 font-mono text-slate-400",
            "The broker did not report this.".into(),
        ),
    }
}

/// The "Unrealized" cell: `(text, class, title)`, the broker's unrealized
/// P&L and its fraction of cost basis as a percentage.
pub fn unrealized_cell(
    row: &PositionRow,
    broker_unavailable: bool,
) -> (String, &'static str, String) {
    use crate::components::account_panel::{
        format_signed_money, format_signed_pct, parse_money, tone_class,
    };
    if broker_unavailable {
        return (
            "unknown".into(),
            "px-4 py-2 font-mono text-amber-700",
            "The broker could not be read.".into(),
        );
    }
    if row.broker_qty.is_none() {
        return (
            "—".into(),
            "px-4 py-2 font-mono text-slate-400",
            "Not held at the broker.".into(),
        );
    }
    let Some(raw) = row.unrealized_pl.as_deref() else {
        return (
            "—".into(),
            "px-4 py-2 font-mono text-slate-400",
            "The broker did not report this.".into(),
        );
    };
    let Some(pl) = parse_money(raw) else {
        return (
            raw.to_string(),
            "px-4 py-2 font-mono",
            format!("unrealized_pl {raw} (broker)"),
        );
    };
    let pct = row
        .unrealized_plpc
        .as_deref()
        .and_then(parse_money)
        .map(|f| format!(" ({})", format_signed_pct(f * Decimal::ONE_HUNDRED)))
        .unwrap_or_default();
    let class = match tone_class(pl) {
        "text-up" => "whitespace-nowrap px-4 py-2 font-mono text-up",
        "text-down" => "whitespace-nowrap px-4 py-2 font-mono text-down",
        _ => "whitespace-nowrap px-4 py-2 font-mono text-slate-600",
    };
    let cost = row
        .cost_basis
        .as_deref()
        .map(|c| format!(" against cost_basis {c}"))
        .unwrap_or_default();
    (
        format!("{}{pct}", format_signed_money(pl)),
        class,
        format!("unrealized_pl {raw}{cost} (broker). It moves with the broker's mark."),
    )
}

#[component]
pub fn PositionsPanel(
    rows: ReadSignal<Vec<PositionRow>>,
    broker_unavailable: ReadSignal<bool>,
    /// B4-BL6. True when `GET /positions/ledger` itself failed, as opposed to
    /// succeeding and reporting no row for an instrument. `merge_positions`
    /// cannot tell those apart — it defaults a missing id to `"0"` — so the
    /// distinction has to arrive here separately, exactly like
    /// `broker_unavailable` above.
    ledger_unavailable: ReadSignal<bool>,
    loading: ReadSignal<bool>,
    /// What is armed right now **and** which keys the broker may still be
    /// holding. The second half outlives every arm and is persisted — see
    /// `crate::trading::live_keys` — which is what lets this panel keep
    /// offering a same-key retry after a disarm, a different row's arm, or a
    /// reload (B4-BL1..B4-BL3).
    action: ReadSignal<ActionState>,
    /// False when trading is disarmed on this deployment (`GET /capabilities`
    /// `submit_enabled`). No action button renders at all in that case — a
    /// permanently-disabled control is a dead control.
    can_act: ReadSignal<bool>,
    /// Broker-held stop coverage per position (gap #1), account-wide.
    protection: ReadSignal<crate::trading::protection::ProtectionFetch>,
    /// Gap #20 part 1: each position against the overnight-gap budget.
    gap: ReadSignal<crate::trading::gap::GapColumn>,
    /// Gap #25: the broker's account-wide totals line, or why there is none.
    exposure_note: ReadSignal<Option<String>>,
    /// The US equity session a Close's confirm describes ([`close_shape`],
    /// through [`current_phase`]); `None` while it is being read or could not
    /// be. Re-read by the screen on every arm.
    close_session: ReadSignal<Option<CloseSession>>,
    on_arm: EventHandler<(String, RowAction, String)>,
    on_disarm: EventHandler<()>,
    on_confirm: EventHandler<()>,
) -> Element {
    let rows = rows();
    let broker_unavailable = broker_unavailable();
    let ledger_unavailable = ledger_unavailable();
    let state = panel_state(loading(), rows.is_empty());
    let protection = protection();
    let gap_col = gap();
    // The ledger's held quantities, for matching the gap answer's total;
    // `None` when the ledger could not be read.
    let ledger_held = (!ledger_unavailable).then(|| {
        crate::trading::gap::held_quantities(
            rows.iter()
                .map(|r| (r.instrument_id.as_str(), r.ledger_qty.as_str())),
        )
    });
    let alarm_lines: Vec<String> = match &protection {
        crate::trading::protection::ProtectionFetch::Ready { by_id, .. } => by_id
            .values()
            .filter(|p| p.alarm)
            .map(|p| {
                let who = match &p.requested {
                    Some(r) if r.by == "bot" && !r.strategy_ids.is_empty() => {
                        format!(", strategy {}", r.strategy_ids.join(", "))
                    }
                    Some(r) if r.by == "bot" => ", a strategy".to_string(),
                    _ => ", manual".to_string(),
                };
                format!(
                    "{} ({} uncovered{who})",
                    p.instrument_id,
                    p.uncovered_qty.clone().unwrap_or_default()
                )
            })
            .collect(),
        _ => Vec::new(),
    };
    rsx! {
        div {
            div { class: "mb-2 flex items-baseline gap-2",
                h2 { class: "text-base font-semibold text-slate-900", "Positions" }
                span { class: crate::components::ui::MICRO_LABEL, "Account-wide" }
            }
            if !alarm_lines.is_empty() {
                div { class: "mb-2 rounded-lg bg-live px-4 py-2 text-sm font-semibold text-on-fill", role: "alert",
                    "{alarm_lines.len()} position(s) asked for a broker-held stop that the broker is not holding, account-wide: {alarm_lines.join(\"; \")}."
                }
            }
            div { class: "overflow-x-auto rounded-xl border border-slate-200 bg-white",
                table { class: "min-w-full divide-y divide-slate-200 text-left text-sm",
                    thead { class: "bg-slate-100 text-xs font-medium text-slate-500",
                        tr {
                            th { class: "px-4 py-2", "Instrument" }
                            th { class: "px-4 py-2", title: "The quantity a close would act on",
                                "Ledger qty"
                            }
                            th { class: "px-4 py-2", "Broker qty" }
                            th { class: "px-4 py-2", "Live qty" }
                            th { class: "px-4 py-2", "Avg price" }
                            th { class: "px-4 py-2",
                                title: "The broker's market value at its own last price, sign included. Not recomputed here.",
                                "Mkt value"
                            }
                            th { class: "px-4 py-2",
                                title: "The broker's unrealized P&L against its average entry. Broker-reported; it moves with the broker's mark.",
                                "Unrealized"
                            }
                            th { class: "px-4 py-2", title: "Broker-held stop orders, account-wide", "Stop" }
                            th { class: "px-4 py-2", title: "Account-wide, against the daily-loss budget", "Overnight gap" }
                            th { class: "px-4 py-2", "Actions" }
                        }
                    }
                    tbody { class: "divide-y divide-slate-100",
                        match state {
                            PanelState::Loading => rsx! {
                                tr {
                                    td { class: "px-4 py-3 text-slate-400", colspan: COLS,
                                        "Loading positions…"
                                    }
                                }
                            },
                            PanelState::Empty => rsx! {
                                tr {
                                    td { class: "px-4 py-3 text-slate-400", colspan: COLS,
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
                                // Every control that can reach a broker is
                                // gated on `can_act` HERE, not just the two
                                // arm buttons -- including the confirm row and
                                // the retry control (whole-branch review, M3).
                                // A capabilities flip to disarmed between arm
                                // and confirm used to leave Confirm live; it
                                // now takes the whole confirm row with it. The
                                // settled OUTCOME text is deliberately not
                                // gated: an operator must still be able to read
                                // what their last action did after trading is
                                // disarmed.
                                let can_act_now = can_act();
                                let action_now = action();
                                let confirming = can_act_now
                                    .then(|| action_now.active())
                                    .flatten()
                                    .filter(|a| a.instrument_id == row.instrument_id)
                                    .cloned();
                                let retry_here = can_act_now
                                    .then(|| action_now.retryable())
                                    .flatten()
                                    .filter(|a| a.instrument_id == row.instrument_id)
                                    .cloned();
                                let settled_here = match &action_now.phase {
                                    ActionPhase::Settled { armed, outcome }
                                        if armed.instrument_id == row.instrument_id =>
                                    {
                                        Some(outcome.clone())
                                    }
                                    _ => None,
                                };
                                rsx! {
                                    tr { key: "{row.instrument_id}", class: row_class,
                                        td { class: "px-4 py-2 font-mono", "{row.instrument_id}" }
                                        // B4-BL6. `merge_positions` defaults a
                                        // missing id to "0"; when the fetch
                                        // itself failed, every id is missing,
                                        // so the honest reading is "unknown",
                                        // not "flat". Never render a figure
                                        // here that we could not actually read.
                                        td {
                                            class: if ledger_unavailable {
                                                "px-4 py-2 font-mono font-semibold text-amber-700"
                                            } else {
                                                "px-4 py-2 font-mono font-semibold"
                                            },
                                            if ledger_unavailable {
                                                "unknown"
                                            } else {
                                                "{row.ledger_qty}"
                                            }
                                        }
                                        td { class: "px-4 py-2 font-mono", "{qty_cell(row.broker_qty.as_deref())}" }
                                        td { class: "px-4 py-2 font-mono", "{qty_cell(row.live_qty.as_deref())}" }
                                        td { class: "px-4 py-2 font-mono", "{qty_cell(row.avg_price.as_deref())}" }
                                        {
                                            let (text, class, title) = market_value_cell(row, broker_unavailable);
                                            rsx! { td { class, title: "{title}", "{text}" } }
                                        }
                                        {
                                            let (text, class, title) = unrealized_cell(row, broker_unavailable);
                                            rsx! { td { class, title: "{title}", "{text}" } }
                                        }
                                        {
                                            let (label, tone, title) = crate::trading::protection::stop_cell(&protection, &row.instrument_id, row.broker_qty.as_deref());
                                            rsx! {
                                                td { class: "px-4 py-2",
                                                    span { class: crate::components::ui::chip_class(tone), title: "{title}", "{label}" }
                                                }
                                            }
                                        }
                                        {
                                            let (tone, label, title) = crate::trading::gap::gap_cell(&gap_col, &row.instrument_id, (!ledger_unavailable).then_some(row.ledger_qty.as_str()));
                                            rsx! {
                                                td { class: "px-4 py-2",
                                                    span { class: crate::components::ui::chip_class(tone), title: "{title}", "{label}" }
                                                }
                                            }
                                        }
                                        td { class: "px-4 py-2",
                                            if can_act_now {
                                                {
                                                    let in_flight = action_now.is_in_flight();
                                                    let id_close = row.instrument_id.clone();
                                                    let qty_close = row.ledger_qty.clone();
                                                    let id_cancel = row.instrument_id.clone();
                                                    let qty_cancel = row.ledger_qty.clone();
                                                    rsx! {
                                                        button {
                                                            r#type: "button",
                                                            class: "mr-2 {crate::components::ui::BTN_DANGER_OUTLINE}",
                                                            disabled: in_flight,
                                                            "aria-label": "Close position: {row.instrument_id}",
                                                            onclick: move |_| on_arm.call((id_close.clone(), RowAction::Close, qty_close.clone())),
                                                            "Close"
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: crate::components::ui::BTN_ROW,
                                                            disabled: in_flight,
                                                            "aria-label": "Cancel resting orders on {row.instrument_id}",
                                                            onclick: move |_| on_arm.call((id_cancel.clone(), RowAction::CancelOrders, qty_cancel.clone())),
                                                            "Cancel orders"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    if let Some(note) = disagreement_note(broker_disagrees_effective) {
                                        tr { key: "{row.instrument_id}-broker-note",
                                            td { class: "px-4 pb-2 text-xs text-amber-900", colspan: COLS,
                                                "{note}"
                                            }
                                        }
                                    }
                                    if let Some(note) = live_disagreement_note(row.live_disagrees) {
                                        tr { key: "{row.instrument_id}-live-note",
                                            td { class: "px-4 pb-2 text-xs text-sky-900", colspan: COLS,
                                                "{note}"
                                            }
                                        }
                                    }
                                    if let Some(armed) = confirming {
                                        {
                                            let stale = stale_arm_note(&armed.ledger_qty, &row.ledger_qty);
                                            let in_flight = action_now.is_in_flight();
                                            let confirm_disabled = in_flight || stale.is_some();
                                            let prompt = match armed.action {
                                                RowAction::Close => close_confirm_copy(
                                                    &armed.instrument_id,
                                                    &armed.ledger_qty,
                                                    close_shape(
                                                        is_crypto_id(&armed.instrument_id),
                                                        current_phase(
                                                            close_session.read().as_ref(),
                                                            crate::components::ui::now_ns(),
                                                        ),
                                                    ),
                                                ),
                                                RowAction::CancelOrders => format!(
                                                    "Cancel every resting order on {}. This places no order and does not \
                                                     change the position — it removes protective legs if any are resting.",
                                                    armed.instrument_id
                                                ),
                                            };
                                            rsx! {
                                                tr { key: "{row.instrument_id}-confirm",
                                                    td { class: "bg-amber-50 px-4 py-3", colspan: COLS,
                                                        p { class: "mb-2 text-sm text-amber-900", "{prompt}" }
                                                        if let Some(note) = stale.clone() {
                                                            p { class: "mb-2 text-xs font-semibold text-red-700", "{note}" }
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: "mr-2 rounded bg-red-600 px-3 py-1 text-sm font-semibold text-white transition disabled:opacity-50",
                                                            disabled: confirm_disabled,
                                                            onclick: move |_| on_confirm.call(()),
                                                            if in_flight { "Working…" } else { "Confirm" }
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: "rounded bg-white px-3 py-1 text-sm font-semibold text-slate-700 shadow-sm transition disabled:opacity-50",
                                                            disabled: in_flight,
                                                            onclick: move |_| on_disarm.call(()),
                                                            "Cancel"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    if let Some(outcome) = settled_here {
                                        {
                                            let (label, detail) = outcome_copy(&outcome);
                                            let severity = outcome_class(&outcome);
                                            rsx! {
                                                tr { key: "{row.instrument_id}-outcome",
                                                    td { class: "px-4 pb-2 pt-1 text-xs {severity}", colspan: COLS,
                                                        span { class: "font-semibold", "{label}" }
                                                        if !detail.is_empty() {
                                                            span { " — {detail}" }
                                                        }
                                                        // The same-key retry (finding C1). A
                                                        // DISTINCT control from the row's own
                                                        // "Close": this one replays the stored
                                                        // key, so core-api's dedup can fire.
                                                        // Pressing "Close" instead is also safe
                                                        // -- `action::arm` carries the key over
                                                        // for the same row and action -- but the
                                                        // operator should not have to know that.
                                                        if let Some(armed) = retry_here {
                                                            {
                                                                // The SAME staleness rule the confirm
                                                                // row applies. `action::begin` refuses a
                                                                // stale replay either way and now does so
                                                                // WITHOUT throwing the key away; this is
                                                                // what tells the operator why, instead of
                                                                // leaving a live-looking button that
                                                                // silently does nothing. Pressing the
                                                                // row's own "Close" is the way forward --
                                                                // `action::arm` carries this key into it.
                                                                let stale = stale_arm_note(&armed.ledger_qty, &row.ledger_qty);
                                                                let retry_disabled = action_now.is_in_flight() || stale.is_some();
                                                                rsx! {
                                                                    button {
                                                                        r#type: "button",
                                                                        class: "ml-3 rounded bg-amber-600 px-2 py-1 text-xs font-semibold text-white transition disabled:opacity-50",
                                                                        disabled: retry_disabled,
                                                                        onclick: move |_| on_confirm.call(()),
                                                                        "{retry_label(&armed)}"
                                                                    }
                                                                    if let Some(note) = stale {
                                                                        span { class: "ml-3 font-semibold text-red-700", "{note}" }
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
                    }
                }
            }
            if let Some(note) = exposure_note() {
                p { class: "mt-1 text-xs text-slate-500", "{note}" }
            }
            if let Some(note) = crate::trading::gap::total_note(&gap_col, ledger_held.as_ref()) {
                p { class: "mt-1 text-xs text-slate-500", "{note}" }
            }
            match &protection {
                crate::trading::protection::ProtectionFetch::Ready { checked_at_ns, unchecked, .. } => rsx! {
                    p { class: "mt-1 text-xs text-slate-500",
                        "Stops checked {crate::components::ui::format_et(*checked_at_ns)}."
                    }
                    for u in unchecked.iter() {
                        p { key: "{u.broker_symbol}", class: "text-xs text-amber-800",
                            "{u.broker_symbol}: stops not checked ({u.reason})."
                        }
                    }
                },
                _ => rsx! {},
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trading::action::Fate;

    #[test]
    fn the_close_confirm_names_the_quantity_the_server_will_act_on() {
        // Finding I3: three numbers claim to be "the position" and the server
        // uses the ledger one. The confirm copy must name that number, not
        // whichever the row happened to show.
        let copy = close_confirm_copy("AAPL.US", "10", CloseShape::Market);
        assert!(copy.contains("AAPL.US"), "{copy}");
        assert!(copy.contains("10"), "{copy}");
    }

    #[test]
    fn the_close_confirm_says_a_negative_ledger_is_covered_by_buying() {
        // A short's close is a BUY. An operator reading "close -5" must not
        // have to work out which side that is.
        let copy = close_confirm_copy("SOXL.US", "-5", CloseShape::Market);
        assert!(
            copy.to_lowercase().contains("buy"),
            "a short close must name the buy: {copy}"
        );
    }

    #[test]
    fn the_close_confirm_says_a_positive_ledger_is_closed_by_selling() {
        let copy = close_confirm_copy("AAPL.US", "10", CloseShape::Market);
        assert!(
            copy.to_lowercase().contains("sell"),
            "a long close must name the sell: {copy}"
        );
    }

    #[test]
    fn an_unreadable_ledger_quantity_does_not_claim_a_side() {
        // We do not know which side this is. Guessing would put a lie in a
        // confirmation dialog.
        let copy = close_confirm_copy("AAPL.US", "not-a-number", CloseShape::Market);
        let lower = copy.to_lowercase();
        assert!(!lower.contains("sell") && !lower.contains("buy"), "{copy}");
    }

    /// The confirm says what this session's close is: a market order only in
    /// the regular session (and for crypto at any hour), a limit or nothing
    /// before and after it, and a market order that waits for the open
    /// overnight.
    #[test]
    fn the_close_confirm_names_the_order_this_session_sends() {
        assert_eq!(close_shape(false, Some("regular")), CloseShape::Market);
        assert_eq!(
            close_shape(false, Some("pre_market")),
            CloseShape::ExtendedLimit
        );
        assert_eq!(
            close_shape(false, Some("after_hours")),
            CloseShape::ExtendedLimit
        );
        assert_eq!(
            close_shape(false, Some("closed")),
            CloseShape::QueuedForOpen
        );
        assert_eq!(close_shape(false, None), CloseShape::Unknown);
        assert_eq!(close_shape(false, Some("lunch")), CloseShape::Unknown);
        assert_eq!(close_shape(true, Some("closed")), CloseShape::Market);

        let after = close_confirm_copy("AAPL.US", "10", CloseShape::ExtendedLimit);
        assert!(after.contains("extended-hours limit"), "{after}");
        assert!(
            after.contains("through the bid"),
            "a sell meets the bid: {after}"
        );
        assert!(after.contains("sends nothing"), "{after}");
        assert!(!after.contains("market sell"), "{after}");
        let cover = close_confirm_copy("SOXL.US", "-5", CloseShape::ExtendedLimit);
        assert!(
            cover.contains("through the ask"),
            "a buy meets the ask: {cover}"
        );

        let overnight = close_confirm_copy("AAPL.US", "10", CloseShape::QueuedForOpen);
        assert!(overnight.contains("market sell"), "{overnight}");
        assert!(overnight.contains("next regular open"), "{overnight}");

        let unknown = close_confirm_copy("AAPL.US", "10", CloseShape::Unknown);
        assert!(unknown.contains("session is unknown"), "{unknown}");
    }

    /// A phase is described only until the server said it ends, judged when
    /// the confirm is built: an answer that said "regular" until 16:00 is no
    /// answer at 16:01.
    #[test]
    fn a_phase_past_its_end_is_not_described() {
        let session = |until: Option<i64>| CloseSession {
            phase: "regular".into(),
            phase_until_ns: until,
        };
        let until = session(Some(2_000));
        assert_eq!(current_phase(Some(&until), 1_999), Some("regular"));
        assert_eq!(current_phase(Some(&until), 2_000), None);
        assert_eq!(current_phase(Some(&until), 3_000), None);
        let open_ended = session(None);
        assert_eq!(current_phase(Some(&open_ended), i64::MAX), Some("regular"));
        assert_eq!(current_phase(None, 0), None);
    }

    #[test]
    fn a_stale_arm_is_called_out_by_name() {
        // The live cell moved after arming. The panel must say so rather than
        // silently showing two different numbers.
        assert!(stale_arm_note("10", "12").is_some());
        assert!(
            stale_arm_note("10", "10.00").is_none(),
            "scale is not a change"
        );
        assert!(stale_arm_note("10", "10").is_none());
    }

    /// B4-BL8. The defect was that "succeeded with a note" and "failed"
    /// rendered in one identical class, so only the label prefix distinguished
    /// them. Every severity must be visually distinct from every other — the
    /// pairwise assertion is deliberate, since a partial collapse (two of four
    /// sharing) is the same defect at smaller scale.
    #[test]
    fn every_outcome_severity_renders_distinctly() {
        let outcomes = [
            ActionOutcome::Done {
                detail: String::new(),
            },
            ActionOutcome::Attention {
                code: "c".into(),
                detail: String::new(),
            },
            ActionOutcome::Failed {
                code: "c".into(),
                detail: String::new(),
                fate: Fate::Unknown,
            },
            ActionOutcome::Refused {
                code: "c".into(),
                detail: String::new(),
            },
        ];
        for (i, a) in outcomes.iter().enumerate() {
            for b in outcomes.iter().skip(i + 1) {
                assert_ne!(
                    outcome_class(a),
                    outcome_class(b),
                    "{a:?} and {b:?} must not render identically"
                );
            }
        }
    }

    #[test]
    fn an_outcome_renders_its_code_and_detail_as_plain_text() {
        let (label, detail) = outcome_copy(&ActionOutcome::Failed {
            code: "bad_gateway".into(),
            detail: "The broker could not be reached.".into(),
            fate: Fate::Unknown,
        });
        assert!(label.to_lowercase().contains("fail"), "{label}");
        assert_eq!(detail, "The broker could not be reached.");
    }

    #[test]
    fn a_done_outcome_is_never_prefixed_needs_attention_but_still_shows_its_detail() {
        // Whole-branch review, M2: a clean cancel used to read "Needs
        // attention (cancelled)". Keep the count, drop the false alarm.
        let (label, detail) = outcome_copy(&ActionOutcome::Done {
            detail: "3 order(s) cancelled.".into(),
        });
        assert_eq!(label, "Done");
        assert!(
            !label.to_lowercase().contains("attention"),
            "a success must not claim to need attention: {label}"
        );
        assert_eq!(detail, "3 order(s) cancelled.");
    }

    #[test]
    fn a_refusal_reads_as_nothing_sent_rather_than_as_a_failure() {
        // "Failed" and "Needs attention" both leave the operator wondering
        // whether an order is out there. A staleness refusal never left the
        // browser, and that is the first thing its label has to say -- the
        // operator's next decision (arm again vs. wait for the broker) turns
        // entirely on it.
        let (label, detail) = outcome_copy(&ActionOutcome::Refused {
            code: "ledger_moved".into(),
            detail: "Nothing was sent.".into(),
        });
        assert!(
            label.to_lowercase().contains("nothing sent"),
            "a refusal must say nothing was sent: {label}"
        );
        assert!(!label.to_lowercase().contains("failed"), "{label}");
        assert!(!label.to_lowercase().contains("attention"), "{label}");
        assert_eq!(detail, "Nothing was sent.");
    }

    // ---- T-BL1: the order-path properties, RENDERED --------------------
    //
    // Everything above this line tests pure helpers. None of it proved the
    // rsx tree actually uses them, which is where an ordering or gating
    // mistake really lives. `crate::testing` renders the panel to HTML; read
    // its module doc for what that reaches and what it deliberately does not
    // (no clicks, no fetches, no hydration).

    use crate::testing::{count, render};
    use crate::trading::action::{arm, begin, settle, ActionState, RowAction, SettleOutcome};

    /// Plain-value props, so a test can build them: the wrapper creates the
    /// signals *inside* a component, which is the only place a `Signal` can
    /// exist. See `crate::testing`'s module doc.
    #[derive(Props, Clone, PartialEq)]
    struct HarnessProps {
        rows: Vec<PositionRow>,
        action: ActionState,
        can_act: bool,
        #[props(default = crate::trading::protection::ProtectionFetch::Loading)]
        protection: crate::trading::protection::ProtectionFetch,
        #[props(default = crate::trading::gap::GapColumn::Loading)]
        gap: crate::trading::gap::GapColumn,
        #[props(default = false)]
        broker_unavailable: bool,
        #[props(default)]
        exposure_note: Option<String>,
        #[props(default)]
        close_session: Option<CloseSession>,
    }

    #[allow(non_snake_case)]
    fn Harness(props: HarnessProps) -> Element {
        let rows = use_signal(|| props.rows.clone());
        let action = use_signal(|| props.action.clone());
        let can_act = use_signal(|| props.can_act);
        let protection = use_signal(|| props.protection.clone());
        let gap = use_signal(|| props.gap.clone());
        let f = use_signal(|| false);
        let broker_unavailable = use_signal(|| props.broker_unavailable);
        let exposure_note = use_signal(|| props.exposure_note.clone());
        let close_session = use_signal(|| props.close_session.clone());
        rsx! {
            PositionsPanel {
                rows: ReadSignal::from(rows),
                broker_unavailable: ReadSignal::from(broker_unavailable),
                ledger_unavailable: ReadSignal::from(f),
                loading: ReadSignal::from(f),
                action: ReadSignal::from(action),
                can_act: ReadSignal::from(can_act),
                protection: ReadSignal::from(protection),
                gap: ReadSignal::from(gap),
                exposure_note: ReadSignal::from(exposure_note),
                close_session: ReadSignal::from(close_session),
                on_arm: move |_| {},
                on_disarm: move |_| {},
                on_confirm: move |_| {},
            }
        }
    }

    fn row(instrument_id: &str, ledger_qty: &str) -> PositionRow {
        PositionRow {
            instrument_id: instrument_id.into(),
            ledger_qty: ledger_qty.into(),
            broker_qty: Some(ledger_qty.into()),
            live_qty: None,
            avg_price: Some("100".into()),
            ..Default::default()
        }
    }

    fn html(rows: Vec<PositionRow>, action: ActionState, can_act: bool) -> String {
        render(
            Harness,
            HarnessProps {
                broker_unavailable: false,
                exposure_note: None,
                close_session: None,
                rows,
                action,
                can_act,
                protection: crate::trading::protection::ProtectionFetch::Loading,
                gap: crate::trading::gap::GapColumn::Loading,
            },
        )
    }

    fn protection_view(
        id: &str,
        status: &str,
        alarm: bool,
        by: Option<&str>,
    ) -> crate::api::PositionProtectionView {
        crate::api::PositionProtectionView {
            instrument_id: id.into(),
            qty: "1".into(),
            status: status.into(),
            covered_qty: Some("0".into()),
            uncovered_qty: Some("1".into()),
            stops: vec![],
            requested: by.map(|b| crate::api::RequestedStopView {
                by: b.into(),
                strategy_ids: vec!["mom-1".into()],
                stop_px: None,
                requested_qty: "1".into(),
                pending: false,
            }),
            alarm,
            reason: None,
        }
    }

    /// Gap #1: the Stop column, labelled per row, and an alarm banner that
    /// names exactly the alarm instruments.
    #[test]
    fn the_stop_column_and_alarm_banner_render_per_row() {
        let fetch = crate::trading::protection::ProtectionFetch::from_result::<()>(Some(&Ok(
            crate::api::PositionProtectionResponse {
                checked_at_ns: 1_700_000_000_000_000_000,
                stale: false,
                tolerance_pct: "1".into(),
                unchecked: vec![],
                positions: vec![
                    protection_view("BTC-USD.X", "unprotected", true, Some("bot")),
                    protection_view("AAPL.US", "unprotected", false, None),
                ],
            },
        )));
        let out = render(
            Harness,
            HarnessProps {
                broker_unavailable: false,
                exposure_note: None,
                close_session: None,
                rows: vec![row("BTC-USD.X", "1"), row("AAPL.US", "1")],
                action: ActionState::default(),
                can_act: true,
                protection: fetch,
                gap: crate::trading::gap::GapColumn::Loading,
            },
        );
        assert!(out.contains(">Stop<"), "{out}");
        assert!(out.contains("UNPROTECTED · BOT"), "{out}");
        assert!(out.contains("No stop"), "{out}");
        assert!(
            out.contains("1 position(s) asked for a broker-held stop"),
            "{out}"
        );
        assert!(
            out.contains("BTC-USD.X (1 uncovered, strategy mom-1)"),
            "{out}"
        );
        assert!(
            !out.contains("AAPL.US (1 uncovered"),
            "only alarms are named: {out}"
        );
        assert!(out.contains("Stops checked"), "{out}");
    }

    #[test]
    fn the_stop_column_says_checking_and_unavailable_and_rows_span_seven() {
        let loading = html(vec![row("BTC-USD.X", "1")], ActionState::default(), true);
        assert!(loading.contains("Checking…"), "{loading}");
        let empty = html(vec![], ActionState::default(), true);
        assert!(empty.contains("colspan=\"10\""), "{empty}");
        assert_eq!(count(&empty, "colspan=\"8\""), 0, "{empty}");
        let unavailable = render(
            Harness,
            HarnessProps {
                broker_unavailable: false,
                exposure_note: None,
                close_session: None,
                rows: vec![row("BTC-USD.X", "1")],
                action: ActionState::default(),
                can_act: true,
                protection: crate::trading::protection::ProtectionFetch::Unavailable,
                gap: crate::trading::gap::GapColumn::Loading,
            },
        );
        assert!(unavailable.contains(">unavailable<"), "{unavailable}");
    }

    #[test]
    fn the_table_has_ten_columns_with_the_brokers_value_and_its_totals_line() {
        let mut r = row("BTC-USD.X", "1");
        r.market_value = Some("14.672674".into());
        r.unrealized_pl = Some("0.007344".into());
        let out = render(
            Harness,
            HarnessProps {
                rows: vec![r.clone()],
                action: ActionState::default(),
                can_act: true,
                protection: crate::trading::protection::ProtectionFetch::Loading,
                gap: crate::trading::gap::GapColumn::Loading,
                broker_unavailable: false,
                exposure_note: Some(
                    "Broker-reported, account-wide, over the 1 position listed".into(),
                ),
                close_session: None,
            },
        );
        assert_eq!(count(&out, "<th "), 10, "{out}");
        assert!(
            out.contains(">Mkt value<") && out.contains(">Unrealized<"),
            "{out}"
        );
        assert!(out.contains("$14.67"), "{out}");
        assert!(out.contains("Broker-reported, account-wide"), "{out}");
        let down = render(
            Harness,
            HarnessProps {
                rows: vec![r],
                action: ActionState::default(),
                can_act: true,
                protection: crate::trading::protection::ProtectionFetch::Loading,
                gap: crate::trading::gap::GapColumn::Loading,
                broker_unavailable: true,
                exposure_note: None,
                close_session: None,
            },
        );
        assert!(down.contains(">unknown<"), "{down}");
        assert!(
            !down.contains("$14.67"),
            "a broker figure is never shown when the broker could not be read"
        );
    }

    /// Gap #20 part 1: the column, per row, and the account-wide total note.
    #[test]
    fn the_overnight_gap_column_renders_per_row_and_never_reads_unknown_as_within() {
        let view = crate::api::GapPositionsView {
            kill_pct: "5".into(),
            equity: Some("32214".into()),
            positions: vec![crate::api::GapPositionRow {
                instrument_id: "SOXL.US".into(),
                net_qty: "120".into(),
                price: Some("106".into()),
                price_source: None,
                price_age_secs: None,
                stat: crate::api::GapStatView {
                    status: "known".into(),
                    unknown_reason: None,
                },
                row: Some(crate::api::GapRowView {
                    p1_pct: "-14.44".into(),
                    p5_pct: "-6".into(),
                    p50_pct: "0.2".into(),
                    p99_pct: None,
                    sample_count: 500,
                    age_secs: 86_400,
                }),
                verdict: crate::api::GapVerdictView {
                    verdict: "breach".into(),
                    worst_case: Some("1836.86".into()),
                    budget: Some("1610.70".into()),
                    tail: Some("downside".into()),
                    unknown_reason: None,
                },
            }],
            total_worst_case: Some("1836.86".into()),
            rows_excluded_from_total: 0,
            as_of_ns: None,
        };
        let out = render(
            Harness,
            HarnessProps {
                broker_unavailable: false,
                exposure_note: None,
                close_session: None,
                rows: vec![row("SOXL.US", "120"), row("BTC-USD.X", "1")],
                action: ActionState::default(),
                can_act: true,
                protection: crate::trading::protection::ProtectionFetch::Loading,
                gap: crate::trading::gap::GapColumn::from_result::<()>(Some(&Ok(view.clone()))),
            },
        );
        assert!(out.contains("Overnight gap"), "{out}");
        assert!(out.contains("p1 -14.44% · 1836.86 &#62; 1610.70"), "{out}");
        // The answer left BTC-USD.X out, so its total is not the account's.
        assert!(out.contains("Total not shown"), "{out}");
        let matching = render(
            Harness,
            HarnessProps {
                broker_unavailable: false,
                exposure_note: None,
                close_session: None,
                rows: vec![row("SOXL.US", "120")],
                action: ActionState::default(),
                can_act: true,
                protection: crate::trading::protection::ProtectionFetch::Loading,
                gap: crate::trading::gap::GapColumn::from_result::<()>(Some(&Ok(view.clone()))),
            },
        );
        assert!(
            matching.contains("If every position gapped at its tail together"),
            "{matching}"
        );
        let unavailable = render(
            Harness,
            HarnessProps {
                broker_unavailable: false,
                exposure_note: None,
                close_session: None,
                rows: vec![row("SOXL.US", "120")],
                action: ActionState::default(),
                can_act: true,
                protection: crate::trading::protection::ProtectionFetch::Loading,
                gap: crate::trading::gap::GapColumn::Unavailable,
            },
        );
        assert!(unavailable.contains(">unavailable<"), "{unavailable}");
        assert!(!unavailable.contains(" of 1610"), "{unavailable}");
    }

    /// Arm a Close on `instrument_id` against `qty`, returning the state.
    fn armed_on(instrument_id: &str, qty: &str) -> ActionState {
        let mut state = ActionState::default();
        let _ = arm(&mut state, instrument_id, RowAction::Close, qty);
        state
    }

    #[test]
    fn the_confirm_row_renders_on_the_armed_instrument_and_on_no_other() {
        // The single-arm property, as the operator actually sees it. A confirm
        // row on the wrong instrument is a close against a position they are
        // not looking at.
        let rows = vec![row("AAPL.US", "10"), row("BTC-USD.X", "0.5")];
        let out = html(rows, armed_on("BTC-USD.X", "0.5"), true);

        assert_eq!(
            count(&out, "This places a real order, account-wide."),
            1,
            "exactly one confirm row must render: {out}"
        );
        let prompt_at = out.find("This places a real order").expect("a confirm row");
        let btc_at = out.find("BTC-USD.X").expect("the armed row");
        let aapl_at = out.find("AAPL.US").expect("the other row");
        assert!(
            btc_at < prompt_at && aapl_at < btc_at,
            "the confirm must follow the row it belongs to, not the other one"
        );
        assert!(out.contains("Close BTC-USD.X"), "{out}");
        assert!(!out.contains("Close AAPL.US"), "{out}");
    }

    /// The rendered confirm takes the session from the screen: after hours an
    /// equity's Close is described as the limit it is, while crypto's stays a
    /// market order whatever the equity session.
    #[test]
    fn the_rendered_confirm_describes_the_close_this_session_sends() {
        let after_hours = |rows: Vec<PositionRow>, state: ActionState| {
            render(
                Harness,
                HarnessProps {
                    rows,
                    action: state,
                    can_act: true,
                    protection: crate::trading::protection::ProtectionFetch::Loading,
                    gap: crate::trading::gap::GapColumn::Loading,
                    broker_unavailable: false,
                    exposure_note: None,
                    close_session: Some(CloseSession {
                        phase: "after_hours".into(),
                        phase_until_ns: None,
                    }),
                },
            )
        };
        let out = after_hours(vec![row("AAPL.US", "10")], armed_on("AAPL.US", "10"));
        assert!(out.contains("extended-hours limit"), "{out}");
        assert!(!out.contains("market sell"), "{out}");

        let out = after_hours(vec![row("BTC-USD.X", "0.5")], armed_on("BTC-USD.X", "0.5"));
        assert!(out.contains("market sell"), "crypto has no session: {out}");
    }

    /// A session answer whose phase has ended by the time the confirm renders
    /// is not described as current: the confirm says the session is unknown
    /// rather than "market" from a regular session that closed meanwhile.
    #[test]
    fn the_rendered_confirm_does_not_describe_an_ended_phase() {
        let out = render(
            Harness,
            HarnessProps {
                rows: vec![row("AAPL.US", "10")],
                action: armed_on("AAPL.US", "10"),
                can_act: true,
                protection: crate::trading::protection::ProtectionFetch::Loading,
                gap: crate::trading::gap::GapColumn::Loading,
                broker_unavailable: false,
                exposure_note: None,
                close_session: Some(CloseSession {
                    phase: "regular".into(),
                    phase_until_ns: Some(1),
                }),
            },
        );
        assert!(out.contains("session is unknown"), "{out}");
        assert!(!out.contains("market sell"), "{out}");
    }

    #[test]
    fn the_confirm_quotes_the_armed_snapshot_and_not_the_live_cell() {
        // THE property behind spec finding I3 and live rung 8. The operator
        // reviewed a number; a fill moved the row underneath them. The confirm
        // must keep quoting what they reviewed AND say the figure moved --
        // quoting the live cell would be a different trade under the same
        // sentence.
        let state = armed_on("BTC-USD.X", "0.5");
        let out = html(vec![row("BTC-USD.X", "0.75")], state, true);

        assert!(
            out.contains("ledger position of 0.5"),
            "the confirm must quote the ARMED figure: {out}"
        );
        assert!(
            !out.contains("ledger position of 0.75"),
            "the confirm must not quote the live cell: {out}"
        );
        assert!(
            out.contains("changed from 0.5 to 0.75 since you armed this row"),
            "a moved figure must be called out, naming both numbers: {out}"
        );
        // ...and the confirm must be DISABLED, not merely annotated. `begin`
        // would refuse it anyway (`action::begin`'s staleness guard), but a
        // live-looking button that silently does nothing is its own defect.
        assert!(
            out.contains(">Confirm</button>") && out.contains("disabled=true"),
            "a stale confirm must render disabled: {out}"
        );
    }

    #[test]
    fn a_disarmed_deployment_renders_no_mutating_control_but_still_shows_the_outcome() {
        // `can_act` false is the capabilities flip. Every control that can
        // reach a broker goes -- including the confirm row and the retry, not
        // just the two arm buttons (whole-branch review, M3). The settled
        // OUTCOME deliberately stays: an operator must still be able to read
        // what their last action did after trading is disarmed.
        let mut state = ActionState::default();
        let _ = arm(&mut state, "BTC-USD.X", RowAction::Close, "0.5");
        let sent = begin(&mut state, "0.5").expect("confirm");
        assert_eq!(
            settle(
                &mut state,
                &sent.client_order_id,
                ActionOutcome::Failed {
                    code: "bad_gateway".into(),
                    detail: "may or may not have reached the broker".into(),
                    fate: Fate::Unknown,
                },
            ),
            SettleOutcome::Settled
        );

        let rows = vec![row("BTC-USD.X", "0.5")];

        // A SETTLED row with a live key: arm buttons and the retry control.
        let armed_out = html(rows.clone(), state.clone(), true);
        assert!(armed_out.contains("Retry (same key)"), "{armed_out}");
        assert!(armed_out.contains(">Close<"), "{armed_out}");

        let disarmed_out = html(rows.clone(), state.clone(), false);
        assert!(!disarmed_out.contains("Retry (same key)"), "{disarmed_out}");
        assert!(!disarmed_out.contains(">Close<"), "{disarmed_out}");
        assert!(!disarmed_out.contains("Cancel orders"), "{disarmed_out}");
        assert!(
            disarmed_out.contains("may or may not have reached the broker"),
            "the settled outcome must survive a disarm: {disarmed_out}"
        );

        // ...and separately, an ARMED row: the confirm row must go too, not
        // just the arm buttons. This is the M3 defect -- a capabilities flip
        // between arm and confirm used to leave Confirm live -- and it needs
        // its own scenario because `retryable()` matches only `Settled` while
        // the confirm row needs `active()`, so the two can never be on screen
        // at the same time. Caught by mutation-testing this test: ungating
        // `confirming` from `can_act` passed the first draft, which checked
        // only the buttons above.
        let _ = arm(&mut state, "BTC-USD.X", RowAction::Close, "0.5");
        let armed_confirm = html(rows.clone(), state.clone(), true);
        assert!(
            armed_confirm.contains("This places a real order"),
            "{armed_confirm}"
        );

        let disarmed_confirm = html(rows, state, false);
        assert!(
            !disarmed_confirm.contains("This places a real order"),
            "the confirm row must be gated on can_act too (M3): {disarmed_confirm}"
        );
        assert!(
            !disarmed_confirm.contains(">Confirm</button>"),
            "{disarmed_confirm}"
        );
    }

    #[test]
    fn a_settled_outcome_is_still_on_screen_and_carries_its_severity_class() {
        // No auto-dismiss: the outcome renders from the phase, so it stays
        // until the operator arms something else. Paired with the severity
        // class (B4-BL8) so "succeeded with a note" and "failed" cannot render
        // identically -- previously both were one `text-slate-700` cell.
        let mut state = ActionState::default();
        let _ = arm(&mut state, "BTC-USD.X", RowAction::Close, "0.5");
        let sent = begin(&mut state, "0.5").expect("confirm");
        let _ = settle(
            &mut state,
            &sent.client_order_id,
            ActionOutcome::Done {
                detail: String::new(),
            },
        );

        let out = html(vec![row("BTC-USD.X", "0.5")], state, true);
        assert!(out.contains("Done"), "{out}");
        assert!(
            out.contains(outcome_class(&ActionOutcome::Done {
                detail: String::new()
            })),
            "the severity class must reach the DOM: {out}"
        );
    }

    #[test]
    fn the_retry_control_renders_only_where_the_key_is_live() {
        // It is keyed on the key store, not on the settled outcome -- the two
        // differ on exactly the case that matters. A terminal answer resolves
        // the key, so no retry is offered.
        let mut state = ActionState::default();
        let _ = arm(&mut state, "BTC-USD.X", RowAction::Close, "0.5");
        let sent = begin(&mut state, "0.5").expect("confirm");
        let _ = settle(
            &mut state,
            &sent.client_order_id,
            ActionOutcome::Failed {
                code: "rejected".into(),
                detail: "the risk engine refused it".into(),
                fate: Fate::Known,
            },
        );

        let out = html(vec![row("BTC-USD.X", "0.5")], state, true);
        assert!(
            !out.contains("Retry (same key)"),
            "a resolved key offers no replay: {out}"
        );
    }

    #[test]
    fn an_empty_table_still_renders_its_own_empty_state() {
        let out = html(vec![], ActionState::default(), true);
        assert!(out.contains("No open positions."), "{out}");
    }

    #[test]
    fn the_retry_control_only_claims_a_key_where_one_exists() {
        // A close carries an idempotency key and the label says so -- that is
        // how the operator knows why retrying after a 502 is safe. A cancel
        // places no order and carries no key; claiming one would be a lie.
        let close = Armed {
            instrument_id: "AAPL.US".into(),
            action: RowAction::Close,
            client_order_id: "capy-1".into(),
            ledger_qty: "10".into(),
        };
        let cancel = Armed {
            instrument_id: "AAPL.US".into(),
            action: RowAction::CancelOrders,
            client_order_id: String::new(),
            ledger_qty: "10".into(),
        };
        assert!(retry_label(&close).to_lowercase().contains("same key"));
        assert!(retry_label(&cancel).to_lowercase().contains("retry"));
        assert!(!retry_label(&cancel).to_lowercase().contains("same key"));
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

#[cfg(test)]
mod valuation_tests {
    //! Gap #25: the broker's market value and unrealized P&L columns.
    use super::*;

    fn held() -> PositionRow {
        PositionRow {
            instrument_id: "BTC-USD.X".into(),
            ledger_qty: "0.00022948".into(),
            broker_qty: Some("0.00022948".into()),
            avg_price: Some("63906.79".into()),
            market_value: Some("14.672674".into()),
            cost_basis: Some("14.66533".into()),
            unrealized_pl: Some("0.007344".into()),
            unrealized_plpc: Some("0.0005".into()),
            current_price: Some("63938.79".into()),
            ..Default::default()
        }
    }

    #[test]
    fn the_cells_show_the_brokers_figures() {
        let (text, _, title) = market_value_cell(&held(), false);
        assert_eq!(text, "$14.67");
        assert_eq!(
            title,
            "market_value 14.672674 at current_price 63938.79 (broker)"
        );
        let (text, class, title) = unrealized_cell(&held(), false);
        assert_eq!(text, "+$0.01 (+0.05%)");
        assert!(class.contains("text-up"));
        assert!(title.contains("against cost_basis 14.66533"), "{title}");
    }

    #[test]
    fn a_short_reads_negative_and_a_loss_reads_down() {
        let row = PositionRow {
            broker_qty: Some("-2".into()),
            market_value: Some("-400.50".into()),
            unrealized_pl: Some("-10.25".into()),
            unrealized_plpc: Some("-0.0262".into()),
            ..held()
        };
        assert_eq!(market_value_cell(&row, false).0, "-$400.50");
        let (text, class, _) = unrealized_cell(&row, false);
        assert_eq!(text, "-$10.25 (-2.62%)");
        assert!(class.contains("text-down"));
    }

    #[test]
    fn unknown_absent_and_unreported_are_told_apart() {
        assert_eq!(market_value_cell(&held(), true).0, "unknown");
        assert_eq!(unrealized_cell(&held(), true).0, "unknown");
        let ledger_only = PositionRow {
            broker_qty: None,
            market_value: None,
            unrealized_pl: None,
            ..held()
        };
        assert_eq!(
            market_value_cell(&ledger_only, false),
            (
                "—".to_string(),
                "px-4 py-2 font-mono text-slate-400",
                "Not held at the broker.".to_string()
            )
        );
        let unreported = PositionRow {
            market_value: None,
            unrealized_pl: None,
            ..held()
        };
        assert_eq!(
            market_value_cell(&unreported, false).2,
            "The broker did not report this."
        );
        assert_eq!(
            unrealized_cell(&unreported, false).2,
            "The broker did not report this."
        );
    }
}
