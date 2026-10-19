//! The `/trading` screen: the order ticket, a positions panel, and an orders
//! blotter.
//!
//! **This screen can move money, in three ways.** The ticket
//! (`crate::components::order_ticket`) places real orders through
//! `POST /orders`; the positions panel's per-row **Close** places a real
//! order through `POST /positions/{id}/close` (a market order in the regular
//! session; outside it, what `positions_panel::CloseShape` names); its
//! **Cancel-open-orders** cancels resting orders through
//! `POST /positions/{id}/cancel-orders`. All three start here, in this
//! component, and nowhere else. The admin panic screen is still Branch 5.
//!
//! **This component owns the ticket's phase, and that is deliberate.** The
//! ticket component owns only the draft. Minting the idempotency key
//! (`order::state::review`), the synchronous double-submit guard
//! (`order::state::begin_submit`), and the network call all happen here, so
//! there is exactly one place a submission can start. The guard is the FIRST
//! statement of `on_confirm`, before any `spawn` — a `disabled:` attribute
//! only takes effect after a re-render, so two clicks in one animation frame
//! both see an enabled button.
//!
//! **Data flow:** an HTTP seed (`api::orders`, `api::positions`,
//! `api::ledger_positions`) overlaid with live gateway websocket state.
//! Deliberately seeded from HTTP rather than from the websocket snapshot — the
//! snapshot rebuilds an unbounded Redis set with N sequential GETs on every
//! subscribe, and the client re-subscribes on every reconnect.
//!
//! **The position seeds are re-run, not fetched once** (live paper
//! verification, rung 8). `ledger_positions`/`positions` used to be fetched
//! exactly once per page mount with no `restart()` anywhere in the crate, so
//! the ledger column — the number a Close acts on, the number its confirm copy
//! quotes, and the number `action::begin`'s staleness check compares against —
//! was frozen for the lifetime of the mount while the real position moved
//! underneath it. They are now re-seeded whenever an `order.update` changes an
//! order's fill state and whenever any action settles. That is necessary but
//! not sufficient, which is why [`ledger_recheck`] exists.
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
//!
//! **The in-flight-order resume runs post-hydration, not in a `use_signal`
//! initializer.** The phase signal is always seeded with `Editing` —
//! structurally identical to what the server renders — and a `use_effect`
//! applies [`resume_in_flight`]'s result afterward. Doing this synchronously
//! during the first render (the earlier design) would have made the
//! client's very first render add whole subtrees (`ReviewPanel`,
//! `OutcomePanel`) the server-rendered markup never had, which Dioxus 0.7
//! hydration cannot reconcile by node id. See [`resume_in_flight`]'s doc.

use dioxus::prelude::*;

use crate::api;
use crate::components::order_ticket::OrderTicket;
use crate::components::positions_panel::PositionsPanel;
use crate::components::unconfirmed_submissions::UnconfirmedSubmissions;
use crate::components::unresolved_keys::UnresolvedKeys;
use crate::csrf::use_csrf_token;
use crate::order::persist;
use crate::order::state::{self, SubmitOutcome, TicketPhase};
use crate::order::ticket::{instrument_choices, InstrumentChoice, OrderDraft};
use crate::screens::dashboard::{instruments, status_label};
use crate::trading::action::{self, ActionOutcome, ActionState, Armed, Fate, RowAction};
use crate::trading::blotter::{merge_orders, BlotterRow};
use crate::trading::cancel::CancelOutcome;
use crate::trading::live_keys;
use crate::trading::positions::{ledger_net_qty, merge_positions};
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

/// Look for an order this tab persisted before a reload/remount and, if one
/// is found and it re-validates and belongs to the current session (see
/// `order::persist`'s module doc), the phase to resume into. Important 1
/// (final whole-branch review): if `order::persist` finds an order that was
/// still `Submitting` when the previous instance of this component was
/// destroyed (reload, browser back/forward, or a remount), resume into it as
/// `Settled { .. , outcome: Resumed }` rather than leaving a fresh `Editing`
/// draft -- so a retry with the confirm button replays the SAME
/// `client_order_id` and can hit core-api's duplicate branch instead of
/// minting a second live order.
///
/// **Called from a post-hydration `use_effect`, never from `use_signal`'s
/// initializer.** `sessionStorage` only exists in the browser, so the
/// `web` half of this pair used to run inside `initial_phase`'s
/// `use_signal` initializer -- which executes during the very first render,
/// including the client's first hydration render. The server always renders
/// `Editing`; a mid-flight reload finding a persisted order would then make
/// the client's *first* render add two whole subtrees (`ReviewPanel` and
/// `OutcomePanel` in `components::order_ticket`) that the server-rendered
/// markup never had -- a structural hydration mismatch, on the one screen
/// that places orders. Dioxus 0.7 hydration binds listeners by pre-rendered
/// node id, so that risks a hydration error or a dead/mis-bound handler. The
/// fix is the one Dioxus's own docs give for exactly this shape ("client
/// only data with effects"): seed the signal with `Editing` --
/// structurally identical to the server render -- and apply this function's
/// result from a `use_effect`, which runs only after hydration completes, so
/// the resume shows up through a normal post-mount diff instead.
///
/// A `#[cfg]`-gated free-function pair with the same signature, called
/// unconditionally from that effect -- the same shape `use_live` above
/// already uses. Neither half is itself a Dioxus hook (this is a plain
/// function called from inside `use_effect`'s closure), so this pairing does
/// not add or remove a single hook call on either build: the component still
/// calls exactly the hooks it called before this function existed, in the
/// same order.
#[cfg(feature = "web")]
fn resume_in_flight(choices: &[InstrumentChoice], username: Option<&str>) -> Option<TicketPhase> {
    let reviewed = persist::load_in_flight(choices, username)?;
    Some(TicketPhase::Settled {
        reviewed,
        outcome: SubmitOutcome::Resumed,
    })
}

#[cfg(not(feature = "web"))]
fn resume_in_flight(_choices: &[InstrumentChoice], _username: Option<&str>) -> Option<TicketPhase> {
    // SSR never has a browser `sessionStorage` to read from, and the effect
    // that calls this never fires during SSR's own render anyway (effects
    // are deferred to after mount) -- kept as a real cfg pair, rather than
    // skipping the call on this build, purely so the call site in the effect
    // stays identical between builds.
    None
}

/// A quantity cell. `None` — this source has no row for the instrument —
/// renders as an em dash, which is a different fact from `"0"` ("this source
/// says flat"). Collapsing the two would hide exactly the disagreement the
/// panel exists to surface. The value renders verbatim; money is never
/// reformatted here (CLAUDE.md principle #4).
/// How often broker positions are re-read for the valuation columns.
pub const POSITIONS_REFRESH_MS: u32 = 60_000;

pub(crate) fn qty_cell(value: Option<&str>) -> &str {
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
pub(crate) enum PanelState {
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
pub(crate) fn panel_state(loading: bool, rows_is_empty: bool) -> PanelState {
    if loading {
        PanelState::Loading
    } else if rows_is_empty {
        PanelState::Empty
    } else {
        PanelState::HasRows
    }
}

/// Why the order ticket is not being shown, or `None` to show it.
///
/// Spec finding I5: with `SUBMIT_ENABLED=false` core-api mounts an empty
/// router, so `POST /orders` 404s along with every read endpoint on this
/// screen. Rendering a live-looking ticket over that is worse than rendering
/// none.
///
/// An **unknown** state (`None` — still loading, or `GET /capabilities`
/// failed) shows the ticket. Claiming trading is disarmed when it may be armed
/// is its own kind of wrong, and it is the posture
/// `components::capabilities::disarmed_notice` already takes. If it really is
/// disarmed, core-api answers 404 and the outcome panel says so precisely.
pub fn ticket_hidden_reason(submit_enabled: Option<bool>) -> Option<&'static str> {
    match submit_enabled {
        Some(false) => Some(
            "Trading is disarmed on this deployment — the order, position, \
             account, and admin endpoints are not mounted, so no order can be \
             placed from here.",
        ),
        _ => None,
    }
}

/// Handle a [`state::back_to_edit`] outcome for a caller whose own control is
/// already guarded against firing during `Submitting`. See the module doc's
/// "Caller contract, part two" (`order::state`): both this screen's
/// "Back to edit" and "Start a new order" affordances are disabled by
/// `components::order_ticket` while the ticket is `Submitting`, so
/// [`state::BackToEditOutcome::RefusedInFlight`] is not reachable through this
/// screen's own UI today. The `#[must_use]` outcome is still matched
/// explicitly, never discarded: a future control that *can* reach this while
/// Submitting must be caught here, not silently swallowed.
fn discard_review(phase: &mut TicketPhase) {
    match state::back_to_edit(phase) {
        state::BackToEditOutcome::Discarded => {
            // Important 1 (final whole-branch review): abandoning a reviewed
            // or resumed snapshot -- whether via "Back to edit" or "Start a
            // new order" -- means a LATER remount must not resume back into
            // it. Both callers of this function reach this arm.
            persist::clear_in_flight();
        }
        state::BackToEditOutcome::RefusedUnknownFate => {
            // The controls are disabled for this state; reaching here means one
            // slipped through. The key is kept either way (#81).
            dioxus::logger::tracing::warn!(
                "leaving the ticket refused: the order's fate is unknown -- retry with \
                 the same id"
            );
        }
        state::BackToEditOutcome::RefusedInFlight => {
            // Non-fatal: `dx serve` produces a debug wasm build, which is
            // exactly what the still-owed live verification will use, and a
            // `debug_assert!(false, ..)` here would panic the whole UI mid
            // order with a submission in flight. Record the anomaly instead
            // of killing the page over it -- see MINOR 3, final whole-branch
            // review.
            dioxus::logger::tracing::error!(
                "back_to_edit refused while Submitting -- a control reached this \
                 handler during Submitting and must be removed, not papered over"
            );
        }
    }
}

/// Map a close's [`SubmitOutcome`] onto the positions panel's
/// [`ActionOutcome`].
///
/// A `Duplicate` is a **success**: core-api's dedup fired and no second order
/// was placed. That is precisely the protection the caller-minted key exists
/// to provide (finding B4-C1) — rendering it as a failure would teach the
/// operator to retry past it.
///
/// **This function is where [`Fate`] is decided**, once per wire variant, in
/// an exhaustive match. `Unreachable`, `Failed`, and `Resumed` — plus an `Err`
/// from the call itself — are [`Fate::Unknown`] and therefore the only
/// outcomes `crate::trading::action::begin` will replay under the original
/// key; that set is deliberately identical to
/// [`SubmitOutcome::is_same_id_retryable`]'s. Everything else placed nothing
/// and is [`Fate::Known`]. `Refused` on a close is usually the ordinary
/// "nothing closeable" 409.
///
/// Exhaustive with **no `_` arm** against the real
/// [`SubmitOutcome`] variant list (`order::state.rs:263-320`) — including
/// [`SubmitOutcome::Resumed`], which the brief for this task did not name: it
/// is a variant this type carries for the order-ticket's reload-resume path
/// (never returned by `classify_place_response`), not something a close
/// response can actually be, but the match still has to name it so a future
/// variant added to the enum is a compile error here, not a silent "Failed".
fn close_outcome(r: Result<SubmitOutcome, ServerFnError>) -> ActionOutcome {
    let Ok(outcome) = r else {
        // An Err is either a local refusal that never left this process (the
        // origin guard, the malformed-id check) or a failure of the server-fn
        // call itself -- and from the browser those are indistinguishable.
        // The second may well have run on the server, so the fate is UNKNOWN
        // and the only safe posture is a same-key retry. `api::place_order`'s
        // caller takes the identical line (`Err(_) => SubmitOutcome::
        // Unreachable`, :654): treating an ambiguous outcome as terminal is
        // the dangerous direction, because the operator's next move is then a
        // fresh key.
        return ActionOutcome::Failed {
            code: "refused".into(),
            detail: "The request may never have been sent — it was refused locally, or the call \
                     to the server failed. Retrying reuses the same key, so a duplicate cannot \
                     place a second order."
                .into(),
            fate: Fate::Unknown,
        };
    };
    match outcome {
        SubmitOutcome::Placed { .. } => ActionOutcome::Done {
            detail: String::new(),
        },
        // B4-BL7. A duplicate is the dedup **working** — the arm-time
        // idempotency key did exactly the job Branch 4 exists to do, and no
        // second order reached the broker. Labelling that "Needs attention
        // (duplicate)" made the one outcome that proves the protection
        // functioning read like a problem.
        //
        // `Done` rather than a new variant: its contract is "succeeded, needs
        // no further operator attention, `detail` may carry a plain fact", and
        // that is precisely this. The key lifecycle is unaffected —
        // `is_same_key_retryable` is `false` for both `Done` and `Attention`,
        // and `settle` routes them through the same arm, so this changes what
        // the operator reads and nothing else.
        //
        // This also settles a disagreement inside the codebase: the order
        // ticket has always rendered `Duplicate` with its OK styling
        // (`components::order_ticket::outcome_headline`). The two surfaces now
        // agree.
        SubmitOutcome::Duplicate { prior_status, .. } => ActionOutcome::Done {
            detail: format!(
                "Already submitted — no second order was placed. Prior status: {prior_status}."
            ),
        },
        SubmitOutcome::Rejected { violations, .. } => ActionOutcome::Failed {
            code: "rejected".into(),
            detail: violations
                .iter()
                .map(|v| format!("{}: {}", v.code, v.message))
                .collect::<Vec<_>>()
                .join("; "),
            // The risk engine refused it. Nothing was placed, and a same-key
            // replay would only echo this rejection back
            // (`core-api/src/submit/http.rs:369-384`).
            fate: Fate::Known,
        },
        SubmitOutcome::BadClientOrderId { message } => ActionOutcome::Failed {
            code: "bad_client_order_id".into(),
            detail: format!("This client's key minting is broken — escalate. {message}"),
            // Rejected pre-write-ahead: the key never reached the ledger.
            fate: Fate::Known,
        },
        // B4-BL5, FIXED. These three are refused BEFORE core-api's dedup is
        // consulted, so they say "the far side would not look at this order"
        // rather than "it placed nothing". They are `Fate::NotAttempted`, which
        // `action::settle` treats like a client-side refusal: it leaves the
        // key store exactly as found. Previously they were `Fate::Known`,
        // which resolved the key -- correct about *this* attempt, wrong on a
        // REPLAY of a carried-over key, where a 401 is evidence about the
        // session and not about the ambiguous send that made the key
        // outstanding.
        SubmitOutcome::SessionExpired => ActionOutcome::Failed {
            code: "session_expired".into(),
            detail: "Your session expired. Sign in again.".into(),
            fate: Fate::NotAttempted,
        },
        SubmitOutcome::Forbidden => ActionOutcome::Failed {
            code: "forbidden".into(),
            detail: "Refused. Reload the page to pick up a fresh CSRF token.".into(),
            fate: Fate::NotAttempted,
        },
        SubmitOutcome::Unavailable => ActionOutcome::Failed {
            code: "unavailable".into(),
            detail: "Trading is disarmed on this deployment.".into(),
            fate: Fate::NotAttempted,
        },
        SubmitOutcome::Refused { code } => ActionOutcome::Attention {
            code,
            detail: "The server declined to close — commonly nothing closeable, or the broker \
                     already holds the shares against an earlier close."
                .into(),
        },
        SubmitOutcome::Failed { code } => ActionOutcome::Failed {
            code,
            detail: "The close may or may not have reached the broker. Use “Retry (same key)” — \
                     the original key is replayed, so a duplicate cannot place a second order."
                .into(),
            fate: Fate::Unknown,
        },
        SubmitOutcome::Unreachable => ActionOutcome::Failed {
            code: "unreachable".into(),
            detail: "Could not reach the server. The close may or may not have landed. Use \
                     “Retry (same key)” — the original key is replayed."
                .into(),
            fate: Fate::Unknown,
        },
        SubmitOutcome::Resumed => ActionOutcome::Failed {
            // NOT "unreachable": `order/state.rs:302-312` is explicit that
            // `Resumed`'s own copy "must not claim 'could not reach the
            // server' -- that may never have happened". Reusing the
            // `"unreachable"` code here would make `outcome_copy` render
            // "Failed (unreachable)", the exact claim that doc forbids, even
            // though the detail text below already avoids the wording.
            code: "resumed".into(),
            // Not reachable in practice: `Resumed` is synthesized only for
            // the order ticket's reload-resume path
            // (`order::persist::load_in_flight`), never returned by
            // `classify_place_response`, so `close_position`'s `#[server]`
            // body can never produce it. Named so the match stays exhaustive
            // against the real enum rather than papered over with `_`.
            detail: "The close may or may not have reached the broker. Use “Retry (same key)” — \
                     the original key is replayed, so a duplicate cannot place a second order."
                .into(),
            fate: Fate::Unknown,
        },
    }
}

/// The confirm-time ledger re-read, as a pure decision over its response.
///
/// **This is what makes the staleness guard reachable** (live paper
/// verification, rung 8). The panel's `ledger_qty` column — and therefore the
/// figure `action::begin` compares against — comes from a single
/// `use_resource(api::ledger_positions)` fetch that is never refetched during a
/// confirm, so `begin`'s check compared the armed snapshot against a value that
/// could not move and always matched. Live, that let an armed Close survive a
/// real fill that doubled the server-side position, with Confirm enabled and no
/// stale note.
///
/// So `on_action_confirm` re-reads `GET /positions/ledger` after `begin` has
/// taken the phase to `InFlight` — `begin` must remain the synchronous
/// same-frame double-confirm guard, so no `.await` may precede it — and hands
/// the answer here **before** the close is sent.
///
/// `None` = unchanged; send the close. `Some(outcome)` = do not send; settle
/// the in-flight action with this instead. Both refusal outcomes are
/// [`ActionOutcome::Refused`], and that variant is load-bearing rather than
/// cosmetic: it is how `action::settle` knows the attempt never left the
/// browser and must therefore leave the key store exactly as it
/// found it. Classifying these as `Attention`/`Failed{Fate::Known}` — the
/// earlier shape — read as "provably placed nothing", which is true of *this
/// attempt* and says nothing at all about the ambiguous close that may have
/// preceded it; it silently cleared that close's key, and the next Close minted
/// a fresh one (finding B4-C1).
///
/// Scoped to [`RowAction::Close`] by its only caller. Cancel-open-orders places
/// no order and carries no quantity intent — "cancel every resting order on
/// this instrument" means the same thing whatever the net is — so vetoing an
/// urgent risk action over a figure it does not use would be wolf-crying, and
/// would put a second round trip in front of it.
fn ledger_recheck(
    sent: &Armed,
    fresh: Result<Vec<api::LedgerPositionView>, ServerFnError>,
) -> Option<ActionOutcome> {
    let Ok(rows) = fresh else {
        return Some(ActionOutcome::Refused {
            code: "ledger_unverified".into(),
            detail: "Nothing was sent. The current ledger position could not be read, so the \
                     figure you reviewed could not be confirmed. Try again."
                .into(),
        });
    };
    let current = ledger_net_qty(&rows, &sent.instrument_id);
    if action::still_matches_ledger(sent, Some(&current)) {
        return None;
    }
    Some(ActionOutcome::Refused {
        code: "ledger_moved".into(),
        // Quantities, not a server error string: both figures are decimal
        // quantities this panel already renders verbatim in its own table, and
        // this renders as a text node like every other outcome detail.
        detail: format!(
            "Nothing was sent. The ledger position for {} is now {}, not the {} you reviewed. \
             Arm the row again to act on the new figure.",
            sent.instrument_id, current, sent.ledger_qty
        ),
    })
}

/// Map a cancel's [`CancelOutcome`] onto the positions panel's
/// [`ActionOutcome`]. Exhaustive against [`CancelOutcome`]'s real variant
/// list (`trading/cancel.rs`) — no `_` arm.
///
/// **The error/not-error split is `CancelOutcome::is_error`'s, not this
/// function's** (whole-branch review, I3). Hand-mapping it here a second time
/// is what let the two drift: `Cancelled` — which `cancel.rs` classifies as
/// *not* an error — was rendering as "Needs attention (cancelled)". The match
/// below decides only the *copy* (a code, a detail, and whether the fate is
/// known); `is_error()` alone decides whether that becomes a
/// [`ActionOutcome::Failed`]. A variant added to `CancelOutcome` is still a
/// compile error here, and a variant whose error-ness is changed in
/// `cancel.rs` now changes here automatically.
fn cancel_outcome(r: Result<CancelOutcome, ServerFnError>) -> ActionOutcome {
    let Ok(outcome) = r else {
        // Same reasoning as `close_outcome`'s Err arm: a failed server-fn call
        // may still have run on the server. A cancel places no order, so a
        // replay is harmless either way.
        return ActionOutcome::Failed {
            code: "refused".into(),
            detail: "The request may never have been sent — it was refused locally, or the call \
                     to the server failed. Orders may still be resting."
                .into(),
            fate: Fate::Unknown,
        };
    };
    // `clean` = "succeeded and needs no operator attention at all". Only a
    // full cancel qualifies; `NothingToCancel` is a success the operator
    // should still read, because a position they expected to have protective
    // legs turned out to have none.
    let (code, detail, fate, clean) = match &outcome {
        CancelOutcome::Cancelled { canceled, .. } => (
            "cancelled",
            format!("{canceled} order(s) cancelled."),
            Fate::Known,
            true,
        ),
        CancelOutcome::NothingToCancel => (
            "nothing_to_cancel",
            "No resting orders on this instrument.".to_string(),
            Fate::Known,
            false,
        ),
        CancelOutcome::PartiallyFailed { canceled, failed } => (
            "partial_cancel",
            format!("{canceled} cancelled, {failed} REFUSED — those orders are still resting."),
            // The broker gave a definite answer on each order. Replaying is
            // not a dedup question at all -- the operator can simply press
            // "Cancel orders" again.
            Fate::Known,
            false,
        ),
        CancelOutcome::SessionExpired => (
            "session_expired",
            "Your session expired. Sign in again.".to_string(),
            Fate::Known,
            false,
        ),
        CancelOutcome::Forbidden => (
            "forbidden",
            "Refused. Reload the page to pick up a fresh CSRF token.".to_string(),
            Fate::Known,
            false,
        ),
        CancelOutcome::Unavailable => (
            "unavailable",
            "Unknown instrument, or trading is disarmed on this deployment.".to_string(),
            Fate::Known,
            false,
        ),
        CancelOutcome::Failed { code } => (
            code.as_str(),
            "The cancel failed. Orders may still be resting.".to_string(),
            Fate::Unknown,
            false,
        ),
        CancelOutcome::Unreachable => (
            "unreachable",
            "Could not reach the server. Orders may still be resting.".to_string(),
            Fate::Unknown,
            false,
        ),
    };
    if outcome.is_error() {
        ActionOutcome::Failed {
            code: code.to_string(),
            detail,
            fate,
        }
    } else if clean {
        ActionOutcome::Done { detail }
    } else {
        ActionOutcome::Attention {
            code: code.to_string(),
            detail,
        }
    }
}

/// The session a Close's confirm may describe, from the `GET /market/session`
/// resource's state and value: only a read that has landed and succeeded.
///
/// A resource being re-read keeps its previous value while it is `Pending`,
/// and every Close arm restarts this one, so reading the value alone would
/// describe the session as it was at the last arm, possibly hours ago. While
/// the read is in flight the confirm says the session is unknown instead
/// (`CloseShape::Unknown`); the read is one quick call, so that is brief.
pub(crate) fn settled_session<E>(
    state: UseResourceState,
    value: Option<&Result<api::MarketSessionView, E>>,
) -> Option<crate::components::positions_panel::CloseSession> {
    if state != UseResourceState::Ready {
        return None;
    }
    let view = value?.as_ref().ok()?;
    Some(crate::components::positions_panel::CloseSession {
        phase: view.phase.clone(),
        phase_until_ns: view.phase_until_ns,
    })
}

#[component]
pub fn Trading() -> Element {
    rsx! { TradingScreen { idea_id: None, scan: None } }
}

/// B9: the trading screen opened from a trade idea. The idea id is in the
/// URL, so a reload keeps the link; nothing is loaded until the operator
/// chooses a size and fills the ticket.
#[component]
pub fn TradingIdea(id: String) -> Element {
    rsx! { TradingScreen { idea_id: Some(id), scan: None } }
}

/// #230: the trading screen opened from a scanner row. Keyed by the link, so
/// moving between two rows' links mounts a fresh screen and fills again.
#[component]
pub fn TradingScan(symbol: String, side: String, limit: String) -> Element {
    let key = format!("{symbol}/{side}/{limit}");
    let scan = crate::order::from_scan::ScanPrefill {
        symbol,
        side,
        limit,
    };
    rsx! { TradingScreen { key: "{key}", idea_id: None, scan: Some(scan) } }
}

#[component]
fn TradingScreen(
    idea_id: Option<String>,
    scan: Option<crate::order::from_scan::ScanPrefill>,
) -> Element {
    let (market, status) = use_live(instruments());

    // The ticket's phase, the instrument list it is reviewed against, this
    // session's CSRF token, and the seed fetches for orders/positions/
    // ledger-positions/capabilities/current-user.
    //
    // `use_resource`, not `use_server_future`, for every fetch below: this
    // screen is mounted behind `RequireAuth` + `NavHeader`, and stacking
    // suspending fetches on top of theirs hits a Dioxus 0.7.9 fullstack
    // hydration bug (see `crate::auth::RequireAuth`'s doc comment) that
    // leaves the page permanently non-interactive after a fresh load.
    // `use_resource` never suspends, so each panel/gate fills in after
    // hydration instead of reusing an SSR-computed value.
    //
    // `use_csrf_token` returns None while loading, if the fetch failed, AND
    // permanently when AUTH_ENABLED=false (core-api never mounts /auth/csrf in
    // that mode, and enforces no CSRF check either). None therefore warns and
    // does NOT disable submission — see `api::csrf_header_value`.
    //
    // `phase` is seeded with `Editing` directly -- structurally identical to
    // the server's render. Any in-flight order this tab persisted is applied
    // afterward, from the post-hydration effect below -- see
    // `resume_in_flight`'s doc for why it must not happen here.
    let mut phase = use_signal(|| TicketPhase::Editing);
    let choices = use_hook(instrument_choices);
    let csrf = use_csrf_token();

    // B9: the idea this page was opened for. `use_resource` like every other
    // fetch here (see above); `None` when the page is plain /trading.
    let idea_fetch_id = idea_id.clone();
    let idea_res = use_resource(move || {
        let id = idea_fetch_id.clone();
        async move {
            match id {
                Some(id) => Some(api::idea(id).await),
                None => None,
            }
        }
    });
    // The draft the idea filled, with a counter so a second fill applies.
    let mut seed = use_signal(|| None::<(u64, OrderDraft)>);
    // #230: the draft a scanner row's link fills, or why it cannot. It is
    // filled once on arrival, from an effect so it lands after hydration
    // (the server renders a blank ticket, exactly as for an idea).
    let scan_draft = scan
        .as_ref()
        .map(|p| crate::order::from_scan::draft(&choices, p));
    let fill_scan = scan_draft.clone();
    use_effect(move || {
        if let Some(Ok(d)) = fill_scan.clone() {
            let next = seed.peek().as_ref().map(|(n, _)| n + 1).unwrap_or(1);
            seed.set(Some((next, d)));
        }
    });
    // (idea id, idea symbol) once the ticket has been filled from an idea.
    // The id goes on the order only while the ticket is still for that
    // symbol (`ideas::load::link_applies`).
    let mut idea_link = use_signal(|| None::<(String, String)>);
    let load_csrf = csrf.clone();
    let on_fill_from_idea = move |(id, symbol, draft): (String, String, OrderDraft)| {
        let next = seed.peek().as_ref().map(|(n, _)| n + 1).unwrap_or(1);
        seed.set(Some((next, draft)));
        let first_fill = idea_link
            .peek()
            .as_ref()
            .map(|(i, _)| i != &id)
            .unwrap_or(true);
        idea_link.set(Some((id.clone(), symbol)));
        if first_fill {
            // Audit only; a failure changes nothing about the ticket.
            let token = load_csrf.clone();
            spawn(async move {
                let _ = api::mark_idea_loaded(id, token).await;
            });
        }
    };

    // Blotter row cap (gap #14): the operator can widen past core-api's
    // default 100 up to its 500 hard cap.
    let order_limit = use_signal(|| api::ORDER_LIMITS[0]);
    let mut orders_res = use_resource(move || async move { api::orders(order_limit()).await });
    // `mut`: both are restarted whenever something that can move the
    // server-side position lands -- see the refetch effect below. Before that
    // existed, `ledger_res` was fetched exactly once per page mount, which is
    // what made the panel's ledger column (and the confirm copy quoting it)
    // permanently stale.
    // Gap #25: the broker's valuation moves with its mark, so broker truth is
    // also re-read every minute (one paced broker call per tab per minute).
    let positions_tick = crate::components::ui::use_tick(POSITIONS_REFRESH_MS);
    let mut positions_res = use_resource(move || async move {
        let _ = positions_tick();
        api::positions().await
    });
    // When the broker's figures on screen were read.
    let positions_at = use_memo(move || {
        let _ = positions_res();
        crate::components::ui::now_ns()
    });
    // Gap #1: broker-held stop coverage, re-read every minute and whenever
    // positions are (a fill, a cancel, a close all move it).
    let protection_tick = crate::components::ui::use_tick(60_000);
    let mut protection_res = use_resource(move || async move {
        let _ = protection_tick();
        api::position_protection(true).await
    });
    let protection_fetch = use_memo(move || {
        let fetch =
            crate::trading::protection::ProtectionFetch::from_result(protection_res().as_ref());
        // Re-reading after an order event: the answer on screen may predate
        // it, so it is not green until the new one lands.
        let rereading = *protection_res.state().read() == UseResourceState::Pending;
        fetch.marked_stale(rereading)
    });
    // A stale answer (core-api reused a pass inside its interval) is asked
    // again after the interval: one re-ask at a time, never over a newer
    // answer, and at most twice in a row.
    #[allow(unused_mut)]
    let mut protection_recheck = use_signal(|| (false, 0u8));
    use_effect(move || {
        let stale_at = match &*protection_res.read() {
            Some(Ok(r)) if r.stale => Some(r.checked_at_ns),
            Some(Ok(_)) => {
                protection_recheck.set((false, 0));
                None
            }
            _ => None,
        };
        let (pending, asked) = *protection_recheck.peek();
        if let Some(_at) = stale_at.filter(|_| !pending && asked < 2) {
            protection_recheck.set((true, asked + 1));
            #[cfg(feature = "web")]
            spawn(async move {
                gloo_timers::future::TimeoutFuture::new(PROTECTION_RECHECK_MS).await;
                let (_, asked) = *protection_recheck.peek();
                protection_recheck.set((false, asked));
                // Only if nothing newer arrived meanwhile.
                let current = match &*protection_res.peek() {
                    Some(Ok(r)) => Some(r.checked_at_ns),
                    _ => None,
                };
                if current == Some(_at) {
                    protection_res.restart();
                }
            });
        }
    });
    // Gap #11: account-wide unconfirmed submissions, re-read every 30s and
    // whenever positions or the blotter move.
    let submissions_tick = crate::components::ui::use_tick(30_000);
    let mut submissions_res = use_resource(move || async move {
        let _ = submissions_tick();
        api::unconfirmed_submissions().await
    });
    let submissions_fetch = use_memo(move || submissions_res().map(|r| r.map_err(|_| ())));
    // Gap #20 part 1. Not restarted per order event: each read is a paced
    // account call on the order path's budget. Re-read when the ledger's
    // held quantities differ from the ones the answer was for (the effect
    // below the ledger re-seed), and every 5 minutes, well inside the 30
    // minutes of regular trading a bar price may miss, so a verdict never
    // outlives the price it was judged on by long.
    let gap_tick = crate::components::ui::use_tick(300_000);
    let mut gap_res = use_resource(move || async move {
        let _ = gap_tick();
        api::overnight_gap_positions().await
    });
    let gap_col = use_memo(move || crate::trading::gap::GapColumn::from_result(gap_res().as_ref()));
    let gap_stats_res = use_resource(api::overnight_gap_stats);
    let mut ledger_res = use_resource(api::ledger_positions);
    // The session a Close's confirm describes (`close_shape`): re-read on every
    // arm, so the confirm names the order this session will send. Nothing
    // while that read is in flight (`settled_session`), and the panel drops a
    // phase the server says has ended when it builds the confirm
    // (`current_phase`).
    let mut session_res = use_resource(api::market_session);
    let close_session =
        use_memo(move || settled_session(*session_res.state().read(), session_res.read().as_ref()));
    // B5-BL3: the ONE shared `GET /capabilities` for this page, provided by
    // `RequireAuth`. Mounting a second `use_resource(api::capabilities)` here
    // would fire an independent fetch alongside NavHeader's, as it used to.
    let caps_res = crate::components::capabilities::use_capabilities();
    // Who `sessionStorage` should tell us `phase` belongs to (LOW finding,
    // final whole-branch review): a persisted entry is only ever resumed for
    // the SAME authenticated user that saved it, so a logout followed by a
    // different login in this tab cannot resume a stranger's order.
    // `use_resource` does not suspend, so — unlike the `use_server_future`
    // version this replaced — this can still be `None` (not yet resolved)
    // the first time the post-hydration effect below runs; the effect
    // itself now guards on that explicitly instead of relying on a suspense
    // boundary to guarantee resolution before it ever fires.
    let user_res = use_resource(api::current_user);

    // THE POST-HYDRATION RESUME. Must not read or write `phase` reactively
    // here beyond the guarded `.peek()`/`.set()` below. `user_res()` is a
    // tracked read: if it is still `None` (loading) the first time this
    // effect runs, the effect simply returns and reruns once the resource
    // resolves, rather than treating "not loaded yet" the same as "no
    // user" -- collapsing those two would either skip a legitimate resume
    // or resume into the wrong authenticated user's persisted order. See
    // `resume_in_flight`'s doc for why the resume itself must stay
    // post-hydration.
    let resume_choices = choices.clone();
    use_effect(move || {
        if !matches!(*phase.peek(), TicketPhase::Editing) {
            // Nothing to resume into: the operator (or, defensively, a
            // second firing of this effect) already moved the phase on.
            // Never clobber anything but a still-blank draft.
            return;
        }
        let Some(user_result) = user_res() else {
            // Still loading -- this is a tracked read, so the effect
            // reruns once the resource resolves instead of resuming now
            // with an unknown user.
            return;
        };
        let username = user_result.ok().flatten().map(|u| u.username);
        if let Some(resumed) = resume_in_flight(&resume_choices, username.as_deref()) {
            phase.set(resumed);
        }
    });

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
        let broker = positions_res()
            .and_then(|r| r.ok())
            .map(|r| r.rows)
            .unwrap_or_default();
        merge_positions(&ledger, &broker, &market().positions)
    });

    // THE REFETCH (live paper verification, rung 8). `ledger_res` and
    // `positions_res` are HTTP seeds; nothing used to refetch them, so the
    // ledger column -- the number a close acts on, the number the confirm copy
    // quotes, and the number the staleness guard compares against -- was frozen
    // for the lifetime of the page mount. A fill from the ticket above, a bot,
    // or another tab moved the real position and this page never noticed.
    //
    // The gateway's `order.update` frames are the earliest signal that the
    // ledger may have moved, so a change in any order's fill state triggers a
    // re-seed. Derived from `blotter_rows` (already memoized and `PartialEq`),
    // not from `market()` directly, so a quote tick that leaves the orders
    // untouched produces an equal fingerprint and no fetch. `orders_res` is
    // deliberately NOT restarted here: it feeds `blotter_rows`, and restarting
    // it from its own fingerprint would be a loop.
    let fill_fingerprint = use_memo(move || {
        blotter_rows()
            .iter()
            .map(|r| (r.order_id.clone(), r.status.clone(), r.filled_qty.clone()))
            .collect::<Vec<_>>()
    });
    use_effect(move || {
        if fill_fingerprint().is_empty() {
            // Mount, or a genuinely empty order book. Nothing has been
            // observed that could have moved the ledger since the seed fetch
            // that is already in flight, so do not chase it with a second one.
            return;
        }
        // `Resource::restart` cancels and re-runs the future but leaves the
        // previous value in place (`dioxus-hooks-0.7.9/src/use_resource.rs:
        // 191-195`), so the panel keeps rendering the old rows until the new
        // ones land -- no loading flash, and no window where an armed row
        // vanishes from the table underneath the operator.
        ledger_res.restart();
        positions_res.restart();
        protection_res.restart();
        submissions_res.restart();
    });
    // The gap answer follows the ledger, not order events: one re-read per
    // ledger state it disagrees with (or per ledger state after a failed
    // read), so a race that leaves them apart is asked about once, never in
    // a loop. Either side may be the stale one (the 5-minute tick can see a
    // fee adjustment the ledger has not), so both are re-read. Agreement
    // clears the guard, so returning to a state asked about before is asked
    // about again.
    let ledger_held = use_memo(move || {
        ledger_res().and_then(|r| r.ok()).map(|rows| {
            crate::trading::gap::held_quantities(
                rows.iter()
                    .map(|p| (p.instrument_id.as_str(), p.net_qty.as_str())),
            )
        })
    });
    // Keyed on the pair: a gap answer that moves under an unchanged ledger
    // (a fee adjustment, a failed read recovering) is a new disagreement and
    // re-reads both, while the same pair is asked about only once.
    #[allow(clippy::type_complexity)]
    let mut gap_asked_for = use_signal(|| {
        None::<(
            std::collections::BTreeMap<String, rust_decimal::Decimal>,
            Option<std::collections::BTreeMap<String, rust_decimal::Decimal>>,
        )>
    });
    use_effect(move || {
        let Some(want) = ledger_held() else {
            return;
        };
        // `None` while the first read is in flight; `Some(None)` for a
        // failed read, which no ledger state matches.
        let have = match gap_res() {
            None => return,
            Some(Ok(v)) => Some(crate::trading::gap::held_quantities(
                v.positions
                    .iter()
                    .map(|p| (p.instrument_id.as_str(), p.net_qty.as_str())),
            )),
            Some(Err(_)) => None,
        };
        if have.as_ref() == Some(&want) {
            if gap_asked_for.peek().is_some() {
                gap_asked_for.set(None);
            }
            return;
        }
        let pair = (want, have);
        if gap_asked_for.peek().as_ref() == Some(&pair) {
            return;
        }
        gap_asked_for.set(Some(pair));
        gap_res.restart();
        ledger_res.restart();
    });

    // Gap #14: the websocket frame carries no reason, limit price or origin,
    // so an order that went terminal while the page was open showed its
    // cancel/reject reason only after a reload. Re-seed `GET /orders` when a
    // LIVE frame reports a terminal status. Keyed on the live map alone, so
    // the re-seed (which only changes `orders_res`) cannot retrigger itself.
    let terminal_live = use_memo(move || {
        market()
            .orders
            .values()
            .filter(|u| {
                crate::trading::blotter::is_terminal(&contracts::ws::canonical_status(&u.status))
            })
            .map(|u| (u.order_id.clone(), u.status.clone()))
            .collect::<Vec<_>>()
    });
    use_effect(move || {
        if terminal_live().is_empty() {
            return;
        }
        orders_res.restart();
        submissions_res.restart();
    });

    // Gap #13: an order placed while the page is open arrives as a live-only
    // row with no origin or attribution. Re-seed once per such order, and
    // only for orders inside the seed's window (`reseed_candidates`), so the
    // gateway's older snapshot rows never re-trigger it.
    let mut reseed_asked = use_signal(std::collections::BTreeSet::<String>::new);
    let reseed_now = use_memo(move || match orders_res() {
        Some(Ok(seed)) => {
            crate::trading::blotter::reseed_candidates(&seed, &market().orders, &reseed_asked())
        }
        _ => Vec::new(),
    });
    use_effect(move || {
        let ids = reseed_now();
        if ids.is_empty() {
            return;
        }
        reseed_asked.with_mut(|a| a.extend(ids));
        orders_res.restart();
    });

    // "The broker said nothing" and "we could not ask the broker" must not
    // collapse: if `GET /positions` fails, `position_rows` above still feeds
    // an empty slice into `merge_positions` (the merge itself has no way to
    // represent "unknown"), which would otherwise make every row read
    // `broker_disagrees: true`. Tracking the fetch outcome here, separately
    // from the merge result, is what lets the render gate the per-row flag
    // instead of trusting it blindly.
    let broker_unavailable = use_memo(move || positions_res().is_some_and(|r| r.is_err()));
    let exposure_note = use_memo(move || {
        use crate::trading::positions::{exposure_totals, totals_note, LedgerRead};
        let read = positions_res()?;
        let (broker, unmapped) = match read.as_ref() {
            Ok(r) => (r.rows.as_slice(), r.unmapped.as_deref()),
            Err(_) => (&[][..], None),
        };
        let ledger = match ledger_res() {
            None => LedgerRead::Pending,
            Some(Err(_)) => LedgerRead::Failed,
            Some(Ok(_)) => LedgerRead::Read,
        };
        let totals = exposure_totals(
            broker,
            broker_unavailable(),
            unmapped,
            ledger,
            &position_rows(),
        );
        totals_note(&totals, Some(positions_at()))
    });

    // B4-BL6. The same distinction, for the ledger — and it matters more here,
    // because `ledger_qty` is the number a Close acts on. `merge_positions`
    // defaults a missing id to `"0"`, which is right when the ledger genuinely
    // has no row, and wrong in exactly the same shape as above when the fetch
    // failed and every id is "missing". Observed live: a failed ledger fetch
    // rendered `LEDGER QTY 0` on every row, so "we could not ask" looked
    // identical to "you hold nothing" — the category error this panel's
    // three-number design exists to prevent.
    //
    // Display only. The confirm path already fails closed independently
    // (`ledger_recheck` re-reads authoritatively and refuses on an error), so
    // this changes what the operator sees, not what a Close will do.
    let ledger_unavailable = use_memo(move || ledger_res().is_some_and(|r| r.is_err()));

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

    // `Some(false)` = core-api says trading is disarmed; `None` = we do not
    // know yet, which is a different fact and must not read as disarmed.
    let submit_enabled =
        use_memo(move || caps_res().and_then(|r| r.ok()).map(|c| c.submit_enabled));

    // The positions panel's single, panel-owned action phase (SP3 Branch 4,
    // Task 6): one row armed at a time; see `crate::trading::action`. This
    // screen owns it for the same reason it owns the ticket's `phase` above —
    // the confirm handler, the network call, and the settle are all wired
    // here, so there is exactly one place a Close/Cancel-orders call can
    // start.
    //
    // It carries the key store alongside the phase (B4-BL1..B4-BL4). The phase
    // is transient — one row, replaced by the next arm — while the store
    // outlives every arm and is persisted to `localStorage`, so an idempotency
    // key the broker may still be holding survives arming another row, arming
    // the other action, a disarm, a reload, and a second tab. The residual
    // previously recorded here (the panel had no equivalent of the ticket's
    // `order::persist`) is closed; see `crate::trading::live_keys`.
    let mut action_state = use_signal(ActionState::default);
    // Gap #11: core-api's record of this browser's outstanding keys. Keyed
    // on the ids, so it re-reads when a key is recorded or cleared.
    let key_ids = use_memo(move || {
        action_state
            .read()
            .keys
            .iter()
            .map(|k| k.client_order_id.clone())
            .collect::<Vec<_>>()
    });
    let mut keys_res = use_resource(move || {
        let ids = key_ids();
        // Re-read whenever the account-wide list is (its 30s tick and every
        // order event): a note about a row in flight must not outlive it.
        let _ = submissions_res.read();
        async move {
            if ids.is_empty() {
                return Ok(api::SubmissionList::default());
            }
            api::submissions_for_keys(ids).await
        }
    });
    let keys_fetch = use_memo(move || keys_res().map(|r| r.map_err(|_| ())));

    // The session the persisted key store is scoped to.
    //
    // **Two levels of `Option`, and the outer one is load-bearing.** `None`
    // means `GET /auth/me` has not answered yet; `Some(None)` means it has and
    // there is no authenticated user (an auth-disabled deployment), which is a
    // stable identity with its own tag. Collapsing them — which the first cut
    // of this did — makes the still-loading window look exactly like the
    // auth-disabled deployment, and the live run of 2026-08-02 showed the
    // consequence in the log: every mount ran the restore against the anon tag
    // first and reported `discarding persisted live close keys: they belong to
    // a different authenticated user`. Harmless there, because the effect
    // re-runs when the user lands and the restore succeeds on the second pass
    // — but the same collapse on the *save* side would have written a key
    // under the anon tag that the next reload could never read back, losing it
    // silently. Both sides therefore wait for a real answer.
    //
    // A closure rather than a value because each caller needs the answer at the
    // moment it writes — the same reason `on_confirm` above reads it inline for
    // `order::persist`. Captures only a `Copy` resource handle, so it is itself
    // `Copy` and can be moved into every handler that needs it.
    let username_now = move || user_res().map(|r| r.ok().flatten().map(|u| u.username));

    // Persist the key store, unless the session is not yet known — see above.
    // Skipping is not a silent loss: it leaves exactly the pre-persistence
    // behaviour (the in-memory store is still authoritative for this tab), and
    // it is logged, because a key that fails to persist is a key a reload would
    // drop.
    //
    // #83: what is written is THIS tab's change (`before` -> `keys`) replayed
    // onto storage as it is now, never the whole in-memory copy -- a tab
    // mounted before another tab's ambiguous close would otherwise erase that
    // key. Other tabs' keys read back in the same step are folded into memory.
    let save_keys =
        move |before: &live_keys::LiveKeys, keys: &mut live_keys::LiveKeys| match username_now() {
            Some(username) => {
                let stored = live_keys::load(username.as_deref());
                let merged = live_keys::LiveKeys::apply_changes(&stored, before, keys);
                live_keys::save(&merged, username.as_deref());
                keys.absorb(&merged);
            }
            None => dioxus::logger::tracing::warn!(
                "not persisting live close keys: the authenticated user is not \
             resolved yet, so they cannot be tagged to a session and a reload \
             would discard them"
            ),
        };

    // Restore the persisted keys AFTER hydration, never in the `use_signal`
    // initializer above — the same rule the ticket's resume follows. A
    // `use_signal` initializer runs during the first render, and reading
    // browser storage there would make the client's first tree structurally
    // diverge from the server-rendered one.
    //
    // Scoped to the authenticated user via `order::persist::session_tag`, so a
    // logout followed by a different login does not inherit the previous
    // operator's outstanding keys. The effect re-runs when `user_res` lands,
    // which is why the restore is written as a merge that only ever ADDS keys
    // the store does not have.
    use_effect(move || {
        let Some(username) = username_now() else {
            return; // not yet known — see `username_now`
        };
        let restored = live_keys::load(username.as_deref());
        if restored.is_empty() {
            return;
        }
        let mut state = action_state.write();
        for key in restored.iter() {
            // Never clobber a key this session has already recorded: an
            // in-memory key belongs to a send that happened in THIS tab and is
            // strictly more current than whatever storage held at mount.
            if state.keys.get(&key.instrument_id, key.action).is_none() {
                state.keys.record(
                    &key.instrument_id,
                    key.action,
                    &key.client_order_id,
                    &key.ledger_qty,
                );
            }
        }
    });

    // No action buttons render at all when trading is disarmed on this
    // deployment -- reuses `submit_enabled` rather than re-deriving the same
    // fact from `caps_res` a second time. `None` (still loading, or the fetch
    // failed) reads as "cannot act yet", not as "armed": unlike
    // `ticket_hidden_reason` above (which shows the ticket while unknown),
    // there is no live position data to act on with confidence until
    // capabilities actually resolve.
    let can_act = use_memo(move || submit_enabled().unwrap_or(false));

    // Every ticket transition is owned here, not in the component: the phase
    // is the single place a submission can begin.
    let review_choices = choices.clone();
    let on_review = move |draft: OrderDraft| {
        // `state::review` mints a FRESH client_order_id on every call, and the
        // draft holds none — so an edit can never carry a stale key forward.
        // core-api's duplicate branch echoes the prior order for a reused key
        // without comparing bodies (submit/http.rs:392-406), which would
        // silently drop the new order.
        if let Ok(mut reviewed) = state::review(&draft, &review_choices) {
            // B9: link the order to the idea it was loaded from, while it is
            // still for that idea's instrument. Metadata only.
            if let Some((id, symbol)) = idea_link.peek().as_ref() {
                if crate::ideas::load::link_applies(
                    &review_choices,
                    symbol,
                    &reviewed.request.instrument_id,
                ) {
                    reviewed.request.idea_id = Some(id.clone());
                }
            }
            // FINDING 1 (final whole-branch review): this used to be a bare
            // `phase.set(TicketPhase::Reviewing(reviewed))` with no in-flight
            // check -- reachable if the operator clicks Confirm (phase ->
            // Submitting) and then "Review order" before the re-render
            // disables it. `begin_review` is the same guard shape as
            // `back_to_edit`: it refuses and leaves `Submitting` untouched
            // rather than clobbering the in-flight submission with a freshly
            // minted key.
            let mut p = phase.write();
            match state::begin_review(&mut p, reviewed) {
                state::ReviewOutcome::Applied => {}
                state::ReviewOutcome::RefusedInFlight => {
                    // Non-fatal, same reasoning as `discard_review`'s
                    // debug_assert removal: this must not panic the UI mid
                    // order. The freshly minted snapshot (and its unused key)
                    // is simply dropped.
                    dioxus::logger::tracing::error!(
                        "on_review: refused while Submitting -- a review was \
                         requested while a submission was in flight and has \
                         been discarded rather than clobbering it"
                    );
                }
            }
        }
        // An Err means the draft did not validate. The ticket already renders
        // those issues live and disables its own Review button, so there is
        // nothing to surface here.
    };

    let on_back_to_edit = move |_: ()| {
        discard_review(&mut phase.write());
    };

    let submit_token = csrf.clone();
    let on_confirm = move |_: ()| {
        // THE DOUBLE-SUBMIT GUARD — the first statement, synchronous, before
        // any `spawn` or `.await`. Two clicks in one animation frame both see
        // an enabled button because `disabled:` only applies after a
        // re-render; this read-and-set is what makes the second one a no-op.
        // The write guard is scoped so it is dropped before the spawn.
        let started = {
            let mut p = phase.write();
            state::begin_submit(&mut p)
        };
        let Some(reviewed) = started else {
            // A second click, or a settled outcome that is not retryable:
            // begin_submit already refused, so there is nothing to send.
            return;
        };
        // Important 1 (final whole-branch review): persist the snapshot NOW,
        // synchronously, before the `spawn` below -- a reload or remount a
        // moment from now must find this order still marked in flight, or
        // the next review mints a fresh key for what the operator believes is
        // the same order. Covers both a first submission and a same-key
        // retry, since both paths return here from `begin_submit`.
        //
        // Tagged with the CURRENT session's user (LOW finding, final
        // whole-branch review) so a later restore can refuse to resume this
        // order into a different authenticated user's tab -- see
        // `order::persist`'s module doc.
        let username = user_res()
            .and_then(|r| r.ok())
            .flatten()
            .map(|u| u.username);
        persist::save_in_flight(&reviewed, username.as_deref());
        let token = submit_token.clone();
        spawn(async move {
            // `reviewed.request` is the snapshot frozen at review time — never
            // re-read from the live draft, which is also disabled. The id this
            // response answers is the id that was actually sent, so `settle`
            // can only ever apply it to the matching submission.
            let sent_id = reviewed.request.client_order_id.clone();
            let outcome = match api::place_order(reviewed.request.clone(), token).await {
                Ok(o) => o,
                // The server fn refused (the same-origin guard) or the call
                // never completed. Either way the order's fate is unknown, so
                // the outcome must permit a retry with the SAME key rather
                // than claim nothing happened.
                Err(_) => SubmitOutcome::Unreachable,
            };
            let clears = state::clears_in_flight(&outcome);
            let mut p = phase.write();
            match state::settle(&mut p, &sent_id, outcome) {
                state::SettleOutcome::Applied => {
                    // #81: only a KNOWN fate ends the in-flight marker. After
                    // an unknown one the order may be live at the broker, and
                    // a reload must resume into a same-key retry -- clearing
                    // here left a blank ticket that minted a fresh key.
                    if clears {
                        persist::clear_in_flight();
                    }
                }
                // Nothing in flight to attach this to any more (the operator
                // already left the phase some other way). Not reachable while
                // `back_to_edit` refuses during Submitting, but matched
                // explicitly rather than discarded.
                state::SettleOutcome::Ignored => {}
                state::SettleOutcome::IgnoredMismatchedId => {
                    // Non-fatal: a `debug_assert!(false, ..)` here would panic
                    // a debug wasm build (exactly what `dx serve` and the
                    // still-owed live verification use) with an order in
                    // flight, killing the UI instead of recording the
                    // anomaly. Reachable via the finding-1 race above, so this
                    // must survive it rather than abort. See MINOR 3, final
                    // whole-branch review.
                    dioxus::logger::tracing::error!(
                        "a response for a DIFFERENT order arrived while this one was \
                         in flight -- the remint rule should make this unreachable \
                         within a single ticket instance"
                    );
                }
            }
            // The ticket sits directly above the positions panel, and an order
            // it just placed is the likeliest thing to move the ledger the
            // panel's Close acts on. Re-seed here too rather than rely solely
            // on the websocket round trip (live rung 8).
            ledger_res.restart();
            positions_res.restart();
            protection_res.restart();
            submissions_res.restart();
            keys_res.restart();
            gap_res.restart();
        });
    };

    let on_dismiss = move |_: ()| {
        discard_review(&mut phase.write());
    };

    // The positions panel's arm/disarm/confirm plumbing (SP3 Branch 4, Task
    // 6). Every `#[must_use]` outcome from `crate::trading::action` is
    // matched exhaustively below -- no `let _ =`, no ignored refusal.
    let on_action_arm =
        move |(instrument_id, row_action, ledger_qty): (String, RowAction, String)| {
            if row_action == RowAction::Close {
                session_res.restart();
            }
            // #83: fold in keys other tabs recorded since this one mounted, so
            // an ambiguous close from another tab is reused rather than minted
            // over.
            if let Some(username) = username_now() {
                let stored = live_keys::load(username.as_deref());
                action_state.write().keys.absorb(&stored);
            }
            match action::arm(
                &mut action_state.write(),
                &instrument_id,
                row_action,
                &ledger_qty,
            ) {
                action::ArmOutcome::Armed => {}
                action::ArmOutcome::RefusedInFlight => {
                    // Non-fatal, same reasoning as `discard_review`'s
                    // debug_assert removal: a debug_assert here would panic
                    // the whole UI mid-order in the debug wasm build `dx
                    // serve` produces, with a broker call in flight.
                    dioxus::logger::tracing::error!(
                        "arm refused: a broker call is already in flight -- a control \
                         reached this handler while InFlight and must be disabled, not \
                         papered over"
                    );
                }
            }
        };

    let on_action_disarm = move |_: ()| match action::disarm(&mut action_state.write()) {
        action::DisarmOutcome::Disarmed => {}
        action::DisarmOutcome::RefusedInFlight => {
            dioxus::logger::tracing::error!(
                "disarm refused: a broker call is already in flight -- a control \
                 reached this handler while InFlight and must be disabled, not \
                 papered over"
            );
        }
    };

    // The operator asserting an outstanding key is NOT resting at the broker
    // (B4-BL4's banner). The only path that drops a key without an answer from
    // the far side, deliberately separate from `disarm` so that "not this row
    // right now" and "I checked the blotter and this order does not exist" can
    // never be the same gesture — the copy beside the control states the claim.
    let on_resolve_key = move |(instrument_id, row_action): (String, RowAction)| {
        let mut state = action_state.write();
        let before = state.keys.clone();
        match action::resolve_key(&mut state, &instrument_id, row_action) {
            action::DisarmOutcome::Disarmed => {
                save_keys(&before, &mut state.keys);
            }
            action::DisarmOutcome::RefusedInFlight => {
                dioxus::logger::tracing::error!(
                    "resolve refused: a broker call is already in flight -- a control \
                     reached this handler while InFlight and must be disabled, not \
                     papered over"
                );
            }
        }
    };

    let action_csrf = csrf.clone();
    let on_action_confirm = move |_: ()| {
        // The ledger figure on screen for the row `begin` is about to send,
        // read BEFORE begin so its staleness check compares against what the
        // operator can actually see.
        //
        // This is the CHEAP FIRST LINE, not the guard. It can only ever be as
        // fresh as the last `ledger_res` seed (see the refetch effect above),
        // so it catches a figure that has already visibly moved and — via the
        // `unwrap_or_default()` below — fails closed on a row that has
        // vanished from the table entirely. The authoritative check is
        // `ledger_recheck`, inside the spawn, which cannot run here because
        // nothing may `.await` ahead of `begin`.
        //
        // `actionable`, not `active`: this same handler serves the settled
        // row's "Retry (same key)" control (finding C1), and `active` names
        // only Armed/InFlight. Using `active` here would yield "" on a retry,
        // the exact-string fallback would refuse, and the retry path would be
        // dead on arrival with a green suite.
        let live_qty = action_state
            .read()
            .actionable()
            .map(|a| a.instrument_id.clone())
            .and_then(|id| {
                position_rows()
                    .iter()
                    .find(|r| r.instrument_id == id)
                    .map(|r| r.ledger_qty.clone())
            })
            .unwrap_or_default();

        // MUST be the first statement, synchronous, before any `.await` or
        // `spawn` -- Dioxus polls an async handler once synchronously and a
        // signal write lands immediately, so a second same-frame confirm
        // really does observe `InFlight` and is refused here.
        let Some(sent) = action::begin(&mut action_state.write(), &live_qty) else {
            // Refused: not armed, already in flight, or the ledger figure
            // moved since arming. `begin` has already disarmed where
            // appropriate -- nothing left to send.
            return;
        };

        let token = action_csrf.clone();
        spawn(async move {
            // `sent` is the snapshot `begin` returned -- never re-read from
            // the row or the signal, both of which may have moved on by the
            // time this future runs.
            let outcome = match sent.action {
                RowAction::Close => {
                    // THE STALENESS GUARD'S REAL INPUT (live rung 8). `begin`
                    // above already compared the snapshot against the figure on
                    // screen, but that figure comes from a seed fetch and may be
                    // older than the operator thinks -- so ask the server what
                    // the position is NOW, before placing anything. This is the
                    // first `.await` in this handler and it deliberately sits
                    // after `begin`: `begin` is the same-frame double-confirm
                    // guard and nothing may precede it.
                    match ledger_recheck(&sent, api::ledger_positions().await) {
                        // Refused. Nothing is sent; the refusal settles the
                        // in-flight row so the operator sees which figure they
                        // were saved from.
                        Some(refusal) => refusal,
                        None => close_outcome(
                            api::close_position(
                                sent.instrument_id.clone(),
                                sent.client_order_id.clone(),
                                token,
                            )
                            .await,
                        ),
                    }
                }
                RowAction::CancelOrders => cancel_outcome(
                    api::cancel_orders_for_instrument(sent.instrument_id.clone(), token).await,
                ),
            };
            // Settled with the key ACTUALLY SENT -- never re-read, never
            // re-minted. This is the one place a key becomes outstanding or
            // stops being outstanding as a result of the broker's answer, so
            // it is also the one place the persisted store has to be
            // rewritten: a reload a second from now must find an ambiguous
            // close still marked outstanding, or the next Close mints fresh
            // over an order that may be resting at the broker (B4-BL2).
            let settled = {
                let mut state = action_state.write();
                let before = state.keys.clone();
                let settled = action::settle(&mut state, &sent.client_order_id, outcome);
                save_keys(&before, &mut state.keys);
                settled
            };
            if settled == action::SettleOutcome::Ignored {
                // Non-fatal, same reasoning as elsewhere in this handler set:
                // record the anomaly rather than panic a debug wasm build
                // with a response mid-flight. Should be unreachable -- only
                // one row is ever armed/in-flight at a time -- but matched
                // explicitly rather than discarded.
                dioxus::logger::tracing::error!(
                    "a settled action response did not match the call in flight"
                );
            }
            // Whatever the outcome, the server-side position may have moved --
            // and on a successful close it certainly did. Re-seed rather than
            // wait for the websocket, so the row the operator is looking at
            // (and the figure the next confirm is checked against) reflects it.
            ledger_res.restart();
            positions_res.restart();
            protection_res.restart();
            submissions_res.restart();
            keys_res.restart();
            gap_res.restart();
        });
    };

    let (label, badge_class) = status_label(status());

    rsx! {
        div { class: "min-w-0",
            div { class: "mx-auto max-w-6xl p-6",
                div { class: "mb-4 flex items-center gap-3",
                    h1 { class: "text-2xl font-bold tracking-tight text-slate-900", "Trading" }
                    span { class: "rounded-full px-3 py-1 text-xs font-semibold {badge_class}", "{label}" }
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
                if let Some(reason) = ticket_hidden_reason(submit_enabled()) {
                    div {
                        class: "mb-6 rounded-md bg-amber-50 p-3 text-sm text-amber-900",
                        role: "status",
                        "{reason}"
                    }
                } else {
                    div { class: "mb-6",
                        if idea_id.is_some() {
                            match idea_res() {
                                None | Some(None) => rsx! {
                                    p { class: "mb-3 text-sm text-slate-500", "Loading the idea…" }
                                },
                                Some(Some(Err(_))) => rsx! {
                                    p { class: "mb-3 rounded bg-red-50 p-2 text-sm text-red-800", role: "alert",
                                        "This trade idea could not be read. The ticket below works as usual."
                                    }
                                },
                                Some(Some(Ok(detail))) => rsx! {
                                    IdeaLoadPanel {
                                        idea: detail.idea.clone(),
                                        live: market().quotes
                                            .get(&crate::order::ticket::typed_instrument_id(&choices, &detail.idea.symbol))
                                            .and_then(crate::ws::protocol::effective_mid),
                                        filled: idea_link().is_some(),
                                        on_fill: on_fill_from_idea,
                                    }
                                },
                            }
                        }
                        if let Some(result) = scan_draft.clone() {
                            ScanLoadPanel {
                                result,
                                on_fill: move |d: OrderDraft| {
                                    let next = seed.peek().as_ref().map(|(n, _)| n + 1).unwrap_or(1);
                                    seed.set(Some((next, d)));
                                },
                            }
                        }
                        OrderTicket {
                            phase: ReadSignal::from(phase),
                            csrf_available: csrf.is_some(),
                            on_review,
                            on_back_to_edit,
                            on_confirm,
                            on_dismiss,
                            seed: seed(),
                            held: match positions_res() {
                                Some(Ok(read)) => Some(crate::components::order_ticket::held_from(&read.rows)),
                                _ => None,
                            },
                        }
                    }
                }
                // ABOVE the table on purpose (B4-BL4): the whole point is that
                // it does not depend on a row existing, and a close whose fate
                // is unknown is the most urgent thing on this screen.
                // Gap #11: account-wide and server-backed, so it outlives
                // this tab; above this browser's own keys.
                UnconfirmedSubmissions {
                    list: ReadSignal::from(submissions_fetch),
                    can_lookup: ReadSignal::from(can_act),
                    on_definite: move |_| {
                        submissions_res.restart();
                        keys_res.restart();
                        orders_res.restart();
                    },
                }
                UnresolvedKeys {
                    action: ReadSignal::from(action_state),
                    server: ReadSignal::from(keys_fetch),
                    on_resolve: on_resolve_key,
                }
                {
                    let strip = match gap_stats_res() {
                        Some(Ok(v)) => crate::trading::gap::stats_strip(&v),
                        _ => None,
                    };
                    rsx! {
                        if let Some((tone, text)) = strip {
                            p {
                                class: if tone == crate::components::ui::Tone::Warn { "mb-2 text-xs text-amber-800" } else { "mb-2 text-xs text-slate-500" },
                                role: "status",
                                "{text}"
                            }
                        }
                    }
                }
                PositionsPanel {
                    rows: ReadSignal::from(position_rows),
                    broker_unavailable: ReadSignal::from(broker_unavailable),
                    ledger_unavailable: ReadSignal::from(ledger_unavailable),
                    loading: ReadSignal::from(positions_loading),
                    action: ReadSignal::from(action_state),
                    can_act: ReadSignal::from(can_act),
                    protection: ReadSignal::from(protection_fetch),
                    gap: ReadSignal::from(gap_col),
                    exposure_note: ReadSignal::from(exposure_note),
                    close_session: ReadSignal::from(close_session),
                    on_arm: on_action_arm,
                    on_disarm: on_action_disarm,
                    on_confirm: on_action_confirm,
                }
                div { class: "mt-6",
                    OrdersBlotter {
                        rows: ReadSignal::from(blotter_rows),
                        loading: ReadSignal::from(orders_loading),
                        limit: order_limit,
                        can_act: ReadSignal::from(can_act),
                        on_cancelled: move |_| {
                            orders_res.restart();
                            ledger_res.restart();
                            positions_res.restart();
                            protection_res.restart();
                            submissions_res.restart();
                            keys_res.restart();
                            gap_res.restart();
                        },
                    }
                }
            }
        }
    }
}

/// After a stale protection answer: core-api's pass interval (5s by
/// default) plus slack.
pub const PROTECTION_RECHECK_MS: u32 = 6_000;

/// Which slice of the blotter is showing (gap #14). Working is the default:
/// the orders an operator can still act on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BlotterTab {
    Working,
    Done,
    /// Broker rejections: `oms_orders` rows the broker refused.
    Rejected,
    /// Risk rejections (gap #10): refused by core-api's risk engine, so they
    /// never reached the broker and are not `oms_orders` rows at all.
    RiskRejected,
    All,
}

impl BlotterTab {
    pub const ALL: [BlotterTab; 5] = [
        BlotterTab::Working,
        BlotterTab::Done,
        BlotterTab::Rejected,
        BlotterTab::RiskRejected,
        BlotterTab::All,
    ];

    pub fn label(self) -> &'static str {
        match self {
            BlotterTab::Working => "Working",
            BlotterTab::Done => "Done",
            BlotterTab::Rejected => "Broker rejected",
            BlotterTab::RiskRejected => "Rejected by risk",
            BlotterTab::All => "All",
        }
    }

    /// Whether a row with this canonical status belongs on this tab.
    pub fn keeps(self, status: &str) -> bool {
        let terminal = crate::trading::blotter::is_terminal(status);
        match self {
            BlotterTab::Working => !terminal,
            BlotterTab::Done => terminal && status != "rejected",
            BlotterTab::Rejected => status == "rejected",
            // Never a broker order row: these come from their own read.
            BlotterTab::RiskRejected => false,
            BlotterTab::All => true,
        }
    }
}

/// Which strategy a risk-rejected order named. Caller-supplied metadata, so
/// "Strategy", never "Bot"; and no strategy is not "Manual", because a bot's
/// exits go through the close route, which carries none.
pub fn rejection_origin_label(strategy_id: Option<&str>, version: Option<i32>) -> String {
    match (strategy_id, version) {
        (Some(id), Some(v)) => format!("Strategy · {id} v{v}"),
        (Some(id), None) => format!("Strategy · {id} (version unrecorded)"),
        (None, _) => "No strategy".to_string(),
    }
}

/// Hover text for [`rejection_origin_label`]'s "No strategy".
pub const NO_STRATEGY_TITLE: &str =
    "No strategy on the order: the ticket, MCP, a close or flatten, or a bot's exit (closes carry no strategy).";

/// The size a rejected order asked for: a quantity, a dollar amount, or `—`.
pub fn rejection_size_cell(qty: Option<&str>, notional: Option<&str>) -> String {
    match (qty, notional) {
        (Some(q), _) if !q.is_empty() => q.to_string(),
        (_, Some(n)) if !n.is_empty() => format!("${n} notional"),
        _ => "—".to_string(),
    }
}

/// The price levels a rejected order carried.
pub fn rejection_price_cell(limit: Option<&str>, stop: Option<&str>) -> String {
    match (limit, stop) {
        (Some(l), Some(s)) => format!("stop {s} · limit {l}"),
        (Some(l), None) => l.to_string(),
        (None, Some(s)) => format!("stop {s}"),
        (None, None) => "—".to_string(),
    }
}

/// The blotter's Source cell (gap #13), from the row's submission record.
#[derive(Debug, Clone, PartialEq)]
pub enum SourceCell {
    /// Named a strategy: "{id} · v{n}". Linked only when the id can be put
    /// in a route safely (`api::is_registry_shaped`).
    Strategy {
        id: String,
        label: String,
        linkable: bool,
    },
    /// A manual order loaded from a trade idea, linked to the idea.
    Idea { id: String },
    /// No attribution: the origin label, as before.
    Plain {
        label: &'static str,
        class: &'static str,
    },
}

pub fn source_cell(row: &BlotterRow) -> SourceCell {
    if let Some(id) = row.strategy_id.as_deref() {
        let label = match row.strategy_version {
            Some(v) => format!("{id} · v{v}"),
            None => format!("{id} · version unrecorded"),
        };
        return SourceCell::Strategy {
            id: id.to_string(),
            label,
            linkable: api::is_registry_shaped(id),
        };
    }
    if let Some(id) = row.idea_id.as_deref() {
        if crate::ideas::is_idea_id(id) {
            return SourceCell::Idea { id: id.to_string() };
        }
    }
    let (label, class) = origin_label(&row.origin);
    SourceCell::Plain { label, class }
}

/// Who placed an order, in words. `bot`, `manual` and `external` come from
/// core-api's `Origin`; a live-only row has no origin yet (`—`). External is
/// an order placed outside this platform, which is worth noticing.
pub fn origin_label(origin: &str) -> (&'static str, &'static str) {
    match origin {
        "manual" => ("Manual", "text-slate-500"),
        "bot" => ("Bot", "text-brand-strong"),
        "external" => ("External", "font-semibold text-red-700"),
        "" => ("—", "text-slate-400"),
        _ => ("Other", "text-slate-500"),
    }
}

/// One line for a blotter-row cancel result. Fixed copy only: no server
/// string reaches the screen (`crate::trading::cancel`'s rule).
pub fn blotter_cancel_line(outcome: &Result<CancelOutcome, ServerFnError>) -> (bool, String) {
    match outcome {
        Err(_) => (
            true,
            "The cancel may not have been sent. Orders may still be resting.".to_string(),
        ),
        Ok(o) => {
            let text = match o {
                CancelOutcome::Cancelled { canceled, .. } => format!("{canceled} order(s) cancelled."),
                CancelOutcome::NothingToCancel => "Nothing was resting on that instrument.".to_string(),
                CancelOutcome::PartiallyFailed { canceled, failed } => format!(
                    "{canceled} cancelled, {failed} refused by the broker: those orders are still resting."
                ),
                CancelOutcome::SessionExpired => "Your session expired. Sign in again.".to_string(),
                CancelOutcome::Forbidden => "Refused: reload the page for a fresh token.".to_string(),
                CancelOutcome::Unavailable => "Cancelling is unavailable on this deployment.".to_string(),
                CancelOutcome::Failed { code } => format!("The cancel failed ({code})."),
                CancelOutcome::Unreachable => {
                    "Could not reach the server. The cancel may or may not have landed.".to_string()
                }
            };
            (
                o.is_error() || matches!(o, CancelOutcome::Unreachable),
                text,
            )
        }
    }
}

/// The orders blotter. Rows are keyed on `order_id`, never an index.
///
/// UI review (2026-10) quick wins #5, #12 and #14:
/// - Time and Origin columns. `GET /orders` already returned both.
/// - Side and status as labelled chips, numbers right-aligned in mono.
/// - Working / Done / Rejected / All tabs and a row-cap selector.
/// - Cancel on working rows, through the same per-instrument
///   `POST /positions/{id}/cancel-orders` the positions panel uses. That route
///   needs no position to exist, so an unfilled entry no longer needs Panic
///   to clear it. It cancels EVERY resting order on the instrument, and the
///   button says so.
#[component]
fn OrdersBlotter(
    rows: ReadSignal<Vec<BlotterRow>>,
    loading: ReadSignal<bool>,
    limit: Signal<u32>,
    can_act: ReadSignal<bool>,
    on_cancelled: EventHandler<()>,
) -> Element {
    let mut tab = use_signal(|| BlotterTab::Working);
    // Armed on an instrument AND the working orders that were on screen when
    // the operator armed it. A refetch that changes that set (the entry
    // filled, core-api placed its post-fill stop) disarms the row rather than
    // carrying the confirm over to orders the operator never saw.
    let mut armed = use_signal(|| Option::<(String, Vec<String>)>::None);
    let mut busy = use_signal(|| false);
    let mut result = use_signal(|| Option::<(bool, String)>::None);
    let csrf = crate::csrf::use_csrf_state();
    let mut limit = limit;
    // Risk rejections are their own read (gap #10), polled like the bot
    // panels. Fetched whatever tab is open so its count shows beforehand.
    let rej_tick = crate::components::ui::use_tick(RISK_REJECTIONS_REFRESH_MS);
    let rejections = use_resource(move || async move {
        let _ = rej_tick();
        api::order_rejections(None, limit()).await
    });
    let rejections_now = rejections();
    // Loaded rows, like every other tab's count; the table states the total.
    let rej_count = match &rejections_now {
        Some(Ok(l)) => l.rejections.len().to_string(),
        _ => "—".to_string(),
    };

    let all = rows();
    let shown: Vec<BlotterRow> = all
        .iter()
        .filter(|r| tab().keeps(&r.status))
        .cloned()
        .collect();
    let state = panel_state(loading(), shown.is_empty());
    let count = |t: BlotterTab| all.iter().filter(|r| t.keeps(&r.status)).count();
    let working_ids = |inst: &str| -> Vec<String> {
        let mut ids: Vec<String> = all
            .iter()
            .filter(|r| r.instrument_id == inst && !crate::trading::blotter::is_terminal(&r.status))
            .map(|r| r.order_id.clone())
            .collect();
        ids.sort();
        ids
    };

    let token = csrf.token().map(str::to_string);
    let confirm = move |instrument: String| {
        // Synchronous guard: a second click in the same frame, before the
        // button re-renders disabled, must not send a second cancel.
        if busy() {
            return;
        }
        let token = token.clone();
        busy.set(true);
        result.set(None);
        spawn(async move {
            let outcome = api::cancel_orders_for_instrument(instrument, token).await;
            result.set(Some(blotter_cancel_line(&outcome)));
            busy.set(false);
            armed.set(None);
            on_cancelled.call(());
        });
    };

    rsx! {
        section { class: "overflow-hidden rounded-xl border border-slate-200 bg-white",
            div { class: "flex flex-wrap items-center gap-3 border-b border-slate-200 px-4 py-2.5",
                h2 { class: "text-base font-semibold text-slate-900", "Orders" }
                span { class: crate::components::ui::MICRO_LABEL, "Account-wide · newest first" }
                div { class: "ml-auto flex flex-wrap items-center gap-1", role: "tablist", "aria-label": "Order filter",
                    for t in BlotterTab::ALL {
                        button {
                            key: "{t.label()}",
                            r#type: "button",
                            role: "tab",
                            "aria-selected": if tab() == t { "true" } else { "false" },
                            class: if tab() == t { "min-h-8 rounded-md border border-slate-300 bg-slate-100 px-3 text-[13px] font-medium text-slate-900" } else { "min-h-8 rounded-md px-3 text-[13px] text-slate-600 hover:text-slate-900" },
                            onclick: move |_| tab.set(t),
                            "{t.label()} "
                            span { class: "font-mono text-xs text-slate-500",
                                if t == BlotterTab::RiskRejected { "{rej_count}" } else { "{count(t)}" }
                            }
                        }
                    }
                    label { class: "ml-2 flex items-center gap-1.5 text-xs text-slate-500",
                        "Rows"
                        select {
                            class: "rounded-md border border-slate-300 bg-white px-1.5 py-1 font-mono text-xs text-slate-800",
                            value: "{limit()}",
                            onchange: move |e| {
                                if let Ok(n) = e.value().parse::<u32>() {
                                    limit.set(api::clamp_order_limit(n));
                                }
                            },
                            for n in api::ORDER_LIMITS {
                                option { key: "{n}", value: "{n}", "{n}" }
                            }
                        }
                    }
                }
            }
            if let Some((is_error, line)) = result() {
                div {
                    class: if is_error { "border-b border-red-200 bg-red-50 px-4 py-2 text-sm text-red-800" } else { "border-b border-emerald-200 bg-emerald-50 px-4 py-2 text-sm text-emerald-800" },
                    role: if is_error { "alert" } else { "status" },
                    "{line}"
                }
            }
            if tab() == BlotterTab::RiskRejected {
                RiskRejectionsTable { list: rejections_now.clone().map(|r| r.map_err(|_| ())) }
            } else {
            div { class: "overflow-x-auto",
                table { class: "min-w-full text-left text-[13px]",
                    thead { class: "bg-slate-100 text-xs text-slate-500",
                        tr {
                            th { class: "px-4 py-2 font-medium", scope: "col", "Time" }
                            th { class: "px-3 py-2 font-medium", scope: "col", "Instrument" }
                            th { class: "px-3 py-2 font-medium", scope: "col", title: "Who placed it, from its submission record", "Source" }
                            th { class: "px-3 py-2 font-medium", scope: "col", "Side" }
                            th { class: "px-3 py-2 text-right font-medium", scope: "col", "Qty" }
                            th { class: "px-3 py-2 text-right font-medium", scope: "col", "Limit" }
                            th { class: "px-3 py-2 text-right font-medium", scope: "col", "Filled" }
                            th { class: "px-3 py-2 text-right font-medium", scope: "col", "Avg fill" }
                            th { class: "px-3 py-2 font-medium", scope: "col", "Status" }
                            th { class: "px-4 py-2 font-medium", scope: "col",
                                span { class: "sr-only", "Actions" }
                            }
                        }
                    }
                    tbody { class: "divide-y divide-slate-200",
                        match state {
                            PanelState::Loading => rsx! {
                                tr { td { class: "px-4 py-3 text-slate-500", colspan: "10", "Loading orders…" } }
                            },
                            PanelState::Empty => rsx! {
                                tr { td { class: "px-4 py-3 text-slate-500", colspan: "10",
                                    if tab() == BlotterTab::Working { "No working orders." } else { "No orders." }
                                } }
                            },
                            PanelState::HasRows => rsx! {},
                        }
                        for row in shown.iter() {
                            {
                                let avg_fill_px = qty_cell(non_empty(&row.avg_fill_px)).to_string();
                                let limit_px = row.limit_px.clone().unwrap_or_else(|| "—".to_string());
                                let source = source_cell(row);
                                let working = !crate::trading::blotter::is_terminal(&row.status);
                                let inst = row.instrument_id.clone();
                                let inst_arm = inst.clone();
                                let inst_go = inst.clone();
                                let ids_now = working_ids(&inst);
                                let is_armed = armed()
                                    .is_some_and(|(a, ids)| a == inst && ids == ids_now);
                                let mut go = confirm.clone();
                                rsx! {
                                    tr { key: "{row.order_id}", class: "align-top",
                                        td { class: "whitespace-nowrap px-4 py-2.5 font-mono text-xs text-slate-500",
                                            title: "Order {row.order_id}",
                                            "{crate::components::ui::format_et(row.ts_ns)}"
                                        }
                                        th { class: "px-3 py-2.5 text-left font-mono font-semibold whitespace-nowrap text-slate-900", scope: "row",
                                            "{row.instrument_id}"
                                        }
                                        td { class: "px-3 py-2.5 text-[12.5px] whitespace-nowrap",
                                            match source {
                                                SourceCell::Strategy { id, label, linkable: true } => rsx! {
                                                    Link { class: "text-brand-strong hover:underline", to: crate::app::Route::StrategyDetail { id }, "{label}" }
                                                },
                                                SourceCell::Strategy { label, .. } => rsx! {
                                                    span { class: "text-brand-strong", "{label}" }
                                                },
                                                SourceCell::Idea { id } => rsx! {
                                                    span { class: "text-slate-500", "Manual · " }
                                                    Link { class: "text-emerald-800 hover:underline", to: crate::app::Route::IdeaDetail { id }, "from idea" }
                                                },
                                                SourceCell::Plain { label, class } => rsx! {
                                                    span { class: "{class}", "{label}" }
                                                },
                                            }
                                        }
                                        td { class: "px-3 py-2.5",
                                            span { class: crate::components::ui::chip_class(crate::components::ui::side_tone(&row.side)), "{row.side}" }
                                        }
                                        td { class: "px-3 py-2.5 text-right font-mono", "{row.qty}" }
                                        td { class: "px-3 py-2.5 text-right font-mono text-slate-600", "{limit_px}" }
                                        td { class: "px-3 py-2.5 text-right font-mono", "{row.filled_qty}" }
                                        td { class: "px-3 py-2.5 text-right font-mono", "{avg_fill_px}" }
                                        td { class: "px-3 py-2.5",
                                            span { class: crate::components::ui::chip_class(crate::components::ui::order_status_tone(&row.status)),
                                                "{crate::components::ui::humanize(&row.status)}"
                                            }
                                            if !row.reason.is_empty() {
                                                // A text node, never dangerous_inner_html.
                                                div { class: "mt-1 max-w-xs text-xs text-red-700", "{row.reason}" }
                                            }
                                        }
                                        td { class: "whitespace-nowrap px-4 py-2 text-right",
                                            if working && can_act() {
                                                if is_armed {
                                                    span { class: "inline-flex items-center gap-2",
                                                        button {
                                                            r#type: "button",
                                                            class: crate::components::ui::BTN_DANGER_OUTLINE,
                                                            disabled: busy() || csrf.is_pending(),
                                                            "aria-label": "Confirm: cancel every resting order on {inst}",
                                                            onclick: move |_| go(inst_go.clone()),
                                                            // No count: the route cancels every order the
                                                            // BROKER holds on the symbol, including legs
                                                            // older than this capped list.
                                                            if busy() { "Cancelling…" } else { "Cancel all on {inst}" }
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: crate::components::ui::BTN_ROW,
                                                            disabled: busy(),
                                                            onclick: move |_| armed.set(None),
                                                            "Keep"
                                                        }
                                                    }
                                                } else {
                                                    button {
                                                        r#type: "button",
                                                        class: crate::components::ui::BTN_ROW,
                                                        "aria-label": "Cancel resting orders on {inst}",
                                                        onclick: move |_| {
                                                            result.set(None);
                                                            armed.set(Some((inst_arm.clone(), ids_now.clone())));
                                                        },
                                                        "Cancel…"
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
            p { class: "border-t border-slate-200 px-4 py-2 text-xs text-slate-500",
                "Cancel acts on every resting order for that instrument, including protective legs. A single-order cancel needs a new core-api route."
            }
            }
        }
    }
}

/// How often the risk-rejection log is re-read.
pub const RISK_REJECTIONS_REFRESH_MS: u32 = 30_000;

/// The "Rejected by risk" tab (gap #10). `None` is loading; `Err` is a
/// failed read, shown as fixed copy (no server string reaches the screen).
#[component]
fn RiskRejectionsTable(list: Option<Result<api::RiskRejectionList, ()>>) -> Element {
    rsx! {
        div { class: "border-b border-slate-200 px-4 py-2",
            span { class: crate::components::ui::MICRO_LABEL,
                "Account-wide · every caller (ticket, bots, MCP, closes) · newest first"
            }
        }
        div { class: "overflow-x-auto",
            table { class: "min-w-full text-left text-[13px]",
                thead { class: "bg-slate-100 text-xs text-slate-500",
                    tr {
                        th { class: "px-4 py-2 font-medium", scope: "col", "Time" }
                        th { class: "px-3 py-2 font-medium", scope: "col", "Instrument" }
                        th { class: "px-3 py-2 font-medium", scope: "col", "Side" }
                        th { class: "px-3 py-2 text-right font-medium", scope: "col", "Size" }
                        th { class: "px-3 py-2 text-right font-medium", scope: "col", "Limit / stop" }
                        th { class: "px-4 py-2 font-medium", scope: "col", "Why risk refused it" }
                    }
                }
                tbody { class: "divide-y divide-slate-200",
                    match &list {
                        None => rsx! {
                            tr { td { class: "px-4 py-3 text-slate-500", colspan: "6", "Loading rejections…" } }
                        },
                        Some(Err(())) => rsx! {
                            tr { td { class: "px-4 py-3 text-red-700", colspan: "6", role: "alert",
                                "Could not read the risk-rejection log."
                            } }
                        },
                        Some(Ok(l)) if l.rejections.is_empty() => rsx! {
                            tr { td { class: "px-4 py-3 text-slate-500", colspan: "6", "Nothing has been rejected by risk." } }
                        },
                        Some(Ok(l)) => rsx! {
                            for r in l.rejections.iter() {
                                tr { key: "{r.id}", class: "align-top",
                                    td { class: "whitespace-nowrap px-4 py-2.5 font-mono text-xs text-slate-500",
                                        title: "Order {r.client_order_id}",
                                        "{crate::components::ui::format_et(r.ts_ns)}"
                                    }
                                    th { class: "px-3 py-2.5 text-left font-mono font-semibold whitespace-nowrap text-slate-900", scope: "row",
                                        "{r.instrument_id}"
                                        div {
                                            class: "font-sans text-[11.5px] font-normal text-slate-500",
                                            title: if r.strategy_id.is_none() { NO_STRATEGY_TITLE } else { "" },
                                            "{rejection_origin_label(r.strategy_id.as_deref(), r.strategy_version)}"
                                        }
                                    }
                                    td { class: "px-3 py-2.5",
                                        if let Some(side) = r.side.as_deref() {
                                            span { class: crate::components::ui::chip_class(crate::components::ui::side_tone(side)), "{side}" }
                                        } else {
                                            "—"
                                        }
                                    }
                                    td { class: "px-3 py-2.5 text-right font-mono",
                                        "{rejection_size_cell(r.qty.as_deref(), r.notional.as_deref())}"
                                    }
                                    td { class: "px-3 py-2.5 text-right font-mono text-slate-600",
                                        "{rejection_price_cell(r.limit_price.as_deref(), r.stop_price.as_deref())}"
                                    }
                                    td { class: "px-4 py-2.5",
                                        for (i, v) in r.violations.iter().enumerate() {
                                            div { key: "{i}", class: "mb-1",
                                                span { class: crate::components::ui::chip_class(crate::components::ui::Tone::Bad),
                                                    "{crate::components::ui::humanize(&v.code)}"
                                                }
                                                // A text node, never dangerous_inner_html.
                                                span { class: "ml-2 text-xs text-slate-600", "{v.message}" }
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
        if let Some(Ok(l)) = &list {
            if (l.rejections.len() as i64) < l.total {
                p { class: "border-t border-slate-200 px-4 py-2 text-xs text-slate-500",
                    "Showing the newest {l.rejections.len()} of {l.total}. Raise Rows to see more."
                }
            }
        }
        p { class: "border-t border-slate-200 px-4 py-2 text-xs text-slate-500",
            "Orders the risk engine refused, and Closes outside the regular session refused for want of a reliable price; none reached the broker. Not listed: refusals answered before an order is recorded (a bot entry over the overnight-gap budget or queued for the next open, malformed requests) and orders the broker rejected (Broker rejected tab)."
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Close's confirm describes a session only once its read has landed,
    /// and only until the phase it reported ends: not the previous answer
    /// while an arm's re-read is in flight, not a failed read, and not a
    /// phase that has ended since.
    #[test]
    fn a_close_describes_only_a_landed_unexpired_session() {
        use crate::components::positions_panel::current_phase;
        let view: api::MarketSessionView = serde_json::from_value(serde_json::json!({
            "source": "broker",
            "phase": "regular",
            "phase_until_ns": 2_000,
        }))
        .unwrap();
        let answer: Option<Result<api::MarketSessionView, ()>> = Some(Ok(view));
        let phase = |state, value: Option<&Result<api::MarketSessionView, ()>>, now| {
            current_phase(settled_session(state, value).as_ref(), now).map(str::to_string)
        };

        assert_eq!(
            phase(UseResourceState::Ready, answer.as_ref(), 1_000).as_deref(),
            Some("regular")
        );
        // Re-reading keeps the old value; it is not described meanwhile.
        for state in [
            UseResourceState::Pending,
            UseResourceState::Paused,
            UseResourceState::Stopped,
        ] {
            assert_eq!(phase(state, answer.as_ref(), 1_000), None, "{state:?}");
        }
        assert_eq!(phase(UseResourceState::Ready, answer.as_ref(), 2_000), None);
        assert_eq!(phase(UseResourceState::Ready, Some(&Err(())), 1_000), None);
        assert_eq!(phase(UseResourceState::Ready, None, 1_000), None);
    }

    fn blotter_row(
        strategy: Option<(&str, Option<i32>)>,
        idea: Option<&str>,
        origin: &str,
    ) -> BlotterRow {
        BlotterRow {
            order_id: "capy-1".into(),
            broker_order_id: String::new(),
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            status: "new".into(),
            origin: origin.into(),
            qty: "1".into(),
            filled_qty: "0".into(),
            avg_fill_px: String::new(),
            limit_px: None,
            reason: String::new(),
            ts_ns: 1,
            live: false,
            strategy_id: strategy.map(|(s, _)| s.to_string()),
            strategy_version: strategy.and_then(|(_, v)| v),
            idea_id: idea.map(Into::into),
        }
    }

    #[test]
    fn the_source_cell_names_the_strategy_idea_or_origin() {
        assert_eq!(
            source_cell(&blotter_row(Some(("mom-1", Some(3))), None, "bot")),
            SourceCell::Strategy {
                id: "mom-1".into(),
                label: "mom-1 · v3".into(),
                linkable: true
            }
        );
        assert_eq!(
            source_cell(&blotter_row(Some(("mom-1", None)), None, "bot")),
            SourceCell::Strategy {
                id: "mom-1".into(),
                label: "mom-1 · version unrecorded".into(),
                linkable: true
            }
        );
        // Shown, never linked, when it cannot be put in a route safely.
        assert!(matches!(
            source_cell(&blotter_row(Some(("../x", Some(1))), None, "bot")),
            SourceCell::Strategy {
                linkable: false,
                ..
            }
        ));
        let idea = "idea_0123456789abcdef0123456789abcdef";
        assert_eq!(
            source_cell(&blotter_row(None, Some(idea), "manual")),
            SourceCell::Idea { id: idea.into() }
        );
        // A malformed idea id is not linked: the origin shows instead.
        assert_eq!(
            source_cell(&blotter_row(None, Some("idea_nope"), "manual")),
            SourceCell::Plain {
                label: "Manual",
                class: "text-slate-500"
            }
        );
        assert!(matches!(
            source_cell(&blotter_row(None, None, "external")),
            SourceCell::Plain {
                label: "External",
                ..
            }
        ));
    }

    #[test]
    fn the_risk_rejected_tab_never_keeps_a_broker_row() {
        for status in [
            "new", "accepted", "filled", "canceled", "rejected", "expired", "",
        ] {
            assert!(!BlotterTab::RiskRejected.keeps(status), "{status}");
        }
        // Two different facts, two different labels.
        assert_ne!(
            BlotterTab::Rejected.label(),
            BlotterTab::RiskRejected.label()
        );
        assert_eq!(BlotterTab::Rejected.label(), "Broker rejected");
        assert!(BlotterTab::ALL.contains(&BlotterTab::RiskRejected));
    }

    #[test]
    fn a_rejection_names_its_strategy_never_bot_or_manual() {
        assert_eq!(
            rejection_origin_label(Some("mom-1"), Some(3)),
            "Strategy · mom-1 v3"
        );
        assert_eq!(
            rejection_origin_label(Some("mom-1"), None),
            "Strategy · mom-1 (version unrecorded)"
        );
        assert_eq!(rejection_origin_label(None, Some(3)), "No strategy");
    }

    #[test]
    fn a_rejection_shows_the_size_and_levels_it_asked_for() {
        assert_eq!(rejection_size_cell(Some("0.0001"), None), "0.0001");
        assert_eq!(rejection_size_cell(None, Some("25.00")), "$25.00 notional");
        assert_eq!(rejection_size_cell(Some(""), Some("25")), "$25 notional");
        assert_eq!(rejection_size_cell(None, None), "—");
        assert_eq!(rejection_price_cell(Some("190.5"), None), "190.5");
        assert_eq!(rejection_price_cell(None, Some("180")), "stop 180");
        assert_eq!(
            rejection_price_cell(Some("181"), Some("180")),
            "stop 180 · limit 181"
        );
        assert_eq!(rejection_price_cell(None, None), "—");
    }

    #[test]
    fn a_disarmed_deployment_replaces_the_ticket_with_an_explanation() {
        // Spec finding I5: SUBMIT_ENABLED=false mounts an empty router, so
        // POST /orders 404s along with every read endpoint. A ticket that
        // renders a live-looking button over a 404 is worse than no ticket.
        let reason = ticket_hidden_reason(Some(false)).expect("a reason");
        assert!(reason.to_lowercase().contains("disarmed"), "{reason}");
    }

    #[test]
    fn an_armed_deployment_shows_the_ticket() {
        assert_eq!(ticket_hidden_reason(Some(true)), None);
    }

    #[test]
    fn an_unknown_capability_state_shows_the_ticket_rather_than_claiming_disarmed() {
        // Still loading, or GET /capabilities failed. Claiming trading is
        // disarmed when it may be armed is its own kind of wrong -- the same
        // posture components/capabilities.rs::disarmed_notice already takes.
        // If it really is disarmed, core-api answers 404 and the outcome panel
        // says so.
        assert_eq!(ticket_hidden_reason(None), None);
    }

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

    // -- close_outcome / cancel_outcome (SP3 Branch 4, Task 6 review) --
    //
    // These two mappers carry the branch's central claim -- that a working
    // idempotency/dedup guarantee reads as success, and that core-api's
    // "200 even on partial failure" cancel response reads as an error. Every
    // other module this branch touches (action.rs, cancel.rs,
    // positions_panel.rs) is thoroughly unit-tested; these were the outlier.

    #[test]
    fn a_duplicate_close_is_not_rendered_as_a_failure() {
        // THE property this branch exists to deliver: core-api's
        // ON CONFLICT (client_order_id) DO NOTHING dedup fired and no
        // second order was placed. If this ever regresses to Failed, the
        // panel teaches the operator to retry past a working idempotency
        // guarantee -- exactly finding B4-C1 with the UI now doing the
        // damage instead of a missing key.
        let outcome = close_outcome(Ok(SubmitOutcome::Duplicate {
            client_order_id: "capy-1".into(),
            prior_status: "accepted".into(),
            broker_order_id: Some("b-1".into()),
        }));
        assert!(
            !matches!(outcome, ActionOutcome::Failed { .. }),
            "a Duplicate must never render as Failed: {outcome:?}"
        );
        // B4-BL7. Was `Attention`, which rendered "Needs attention
        // (duplicate)" — the dedup working, labelled as a problem. It is a
        // success, and it says why in the detail.
        let ActionOutcome::Done { detail } = &outcome else {
            panic!("a Duplicate must render as Done, not {outcome:?}");
        };
        assert!(
            detail.contains("no second order was placed"),
            "the detail must still explain what happened: {detail}"
        );
        // The key lifecycle must not have moved with the label: a duplicate is
        // a known fate, so a same-key replay is not offered.
        assert!(!outcome.is_same_key_retryable());
    }

    #[test]
    fn a_placed_close_is_done() {
        let outcome = close_outcome(Ok(SubmitOutcome::Placed {
            client_order_id: "capy-1".into(),
            broker_order_id: "b-1".into(),
        }));
        assert_eq!(
            outcome,
            ActionOutcome::Done {
                detail: String::new()
            }
        );
    }

    #[test]
    fn a_rejected_close_is_a_failure_naming_every_violation() {
        let outcome = close_outcome(Ok(SubmitOutcome::Rejected {
            client_order_id: Some("capy-1".into()),
            violations: vec![
                state::Violation {
                    code: "max_notional".into(),
                    message: "too big".into(),
                },
                state::Violation {
                    code: "market_closed".into(),
                    message: "closed".into(),
                },
            ],
        }));
        let ActionOutcome::Failed { detail, .. } = outcome else {
            panic!("expected Failed, got {outcome:?}");
        };
        assert!(detail.contains("max_notional"), "{detail}");
        assert!(detail.contains("market_closed"), "{detail}");
    }

    #[test]
    fn a_bad_client_order_id_close_is_a_failure() {
        let outcome = close_outcome(Ok(SubmitOutcome::BadClientOrderId {
            message: "malformed".into(),
        }));
        assert!(matches!(outcome, ActionOutcome::Failed { .. }));
    }

    #[test]
    fn a_session_expired_close_is_a_failure() {
        assert!(matches!(
            close_outcome(Ok(SubmitOutcome::SessionExpired)),
            ActionOutcome::Failed { .. }
        ));
    }

    #[test]
    fn a_forbidden_close_is_a_failure() {
        assert!(matches!(
            close_outcome(Ok(SubmitOutcome::Forbidden)),
            ActionOutcome::Failed { .. }
        ));
    }

    #[test]
    fn an_unavailable_close_is_a_failure() {
        assert!(matches!(
            close_outcome(Ok(SubmitOutcome::Unavailable)),
            ActionOutcome::Failed { .. }
        ));
    }

    #[test]
    fn a_refused_close_is_attention_not_failure() {
        // The ordinary "nothing closeable" 409 -- not a failure to retry.
        let outcome = close_outcome(Ok(SubmitOutcome::Refused {
            code: "nothing_closeable".into(),
        }));
        assert!(matches!(outcome, ActionOutcome::Attention { .. }));
    }

    #[test]
    fn a_failed_close_is_a_failure_carrying_the_code() {
        let outcome = close_outcome(Ok(SubmitOutcome::Failed {
            code: "bad_gateway".into(),
        }));
        let ActionOutcome::Failed { code, .. } = outcome else {
            panic!("expected Failed, got {outcome:?}");
        };
        assert_eq!(code, "bad_gateway");
    }

    #[test]
    fn an_unreachable_close_is_a_failure() {
        assert!(matches!(
            close_outcome(Ok(SubmitOutcome::Unreachable)),
            ActionOutcome::Failed { .. }
        ));
    }

    #[test]
    fn a_resumed_close_is_a_failure_that_does_not_claim_unreachable() {
        // Minor (Task 6 review): `order/state.rs` is explicit that
        // `Resumed`'s copy must not claim "could not reach the server" --
        // that may never have happened. `outcome_copy` renders the `code`
        // verbatim as "Failed ({code})", so the code itself must not be
        // "unreachable" either, not just the detail text.
        let outcome = close_outcome(Ok(SubmitOutcome::Resumed));
        let ActionOutcome::Failed { code, detail, .. } = outcome else {
            panic!("expected Failed, got {outcome:?}");
        };
        assert_ne!(code, "unreachable", "must not claim unreachable: {code}");
        assert!(
            !detail.to_lowercase().contains("could not reach"),
            "{detail}"
        );
    }

    #[test]
    fn a_close_request_err_is_a_failure_never_dropped() {
        let outcome = close_outcome(Err(ServerFnError::new("boom")));
        assert!(matches!(outcome, ActionOutcome::Failed { .. }));
    }

    #[test]
    fn a_partially_failed_cancel_is_a_failure() {
        // The "a 200 is not a success" rule: core-api answers 200 even when
        // failed > 0, and cancel.rs::CancelOutcome::is_error already treats
        // this as an error state. The panel's mapper must agree.
        let outcome = cancel_outcome(Ok(CancelOutcome::PartiallyFailed {
            canceled: 1,
            failed: 1,
        }));
        assert!(matches!(outcome, ActionOutcome::Failed { .. }));
    }

    #[test]
    fn a_fully_cancelled_cancel_is_not_a_failure() {
        // cancel.rs names mis-colouring a genuine success as a hazard: it
        // trains the operator to ignore the colour on the one signal that
        // actually matters (PartiallyFailed).
        let outcome = cancel_outcome(Ok(CancelOutcome::Cancelled {
            canceled: 2,
            failed: 0,
        }));
        assert!(!matches!(outcome, ActionOutcome::Failed { .. }));
    }

    #[test]
    fn a_nothing_to_cancel_cancel_is_not_a_failure() {
        // Informational: a position with no protective legs is the normal
        // case for a manually-opened one, not an error.
        let outcome = cancel_outcome(Ok(CancelOutcome::NothingToCancel));
        assert!(!matches!(outcome, ActionOutcome::Failed { .. }));
    }

    #[test]
    fn a_session_expired_cancel_is_a_failure() {
        assert!(matches!(
            cancel_outcome(Ok(CancelOutcome::SessionExpired)),
            ActionOutcome::Failed { .. }
        ));
    }

    #[test]
    fn a_forbidden_cancel_is_a_failure() {
        assert!(matches!(
            cancel_outcome(Ok(CancelOutcome::Forbidden)),
            ActionOutcome::Failed { .. }
        ));
    }

    #[test]
    fn an_unavailable_cancel_is_a_failure() {
        assert!(matches!(
            cancel_outcome(Ok(CancelOutcome::Unavailable)),
            ActionOutcome::Failed { .. }
        ));
    }

    #[test]
    fn a_failed_cancel_carries_the_code() {
        let outcome = cancel_outcome(Ok(CancelOutcome::Failed {
            code: "unreadable_response".into(),
        }));
        let ActionOutcome::Failed { code, .. } = outcome else {
            panic!("expected Failed, got {outcome:?}");
        };
        assert_eq!(code, "unreadable_response");
    }

    #[test]
    fn an_unreachable_cancel_is_a_failure() {
        assert!(matches!(
            cancel_outcome(Ok(CancelOutcome::Unreachable)),
            ActionOutcome::Failed { .. }
        ));
    }

    #[test]
    fn a_cancel_request_err_is_a_failure_never_dropped() {
        let outcome = cancel_outcome(Err(ServerFnError::new("boom")));
        assert!(matches!(outcome, ActionOutcome::Failed { .. }));
    }

    #[test]
    fn a_clean_cancel_is_done_and_never_claims_to_need_attention() {
        // Whole-branch review, M2. `cancel.rs` classifies `Cancelled` as NOT
        // an error and `ActionOutcome::Done` means exactly "succeeded, needs
        // no attention" -- but this mapper was rendering it as
        // "Needs attention (cancelled)". That trains the operator to ignore
        // the label on `partial_cancel`, the one that matters. The count must
        // survive the fix.
        let outcome = cancel_outcome(Ok(CancelOutcome::Cancelled {
            canceled: 3,
            failed: 0,
        }));
        let ActionOutcome::Done { detail } = &outcome else {
            panic!("a clean cancel must be Done, got {outcome:?}");
        };
        assert!(detail.contains('3'), "the count must survive: {detail}");
    }

    /// Every [`CancelOutcome`] variant, constructed once so the routing test
    /// below cannot silently skip one.
    fn every_cancel_outcome() -> Vec<CancelOutcome> {
        vec![
            CancelOutcome::Cancelled {
                canceled: 2,
                failed: 0,
            },
            CancelOutcome::PartiallyFailed {
                canceled: 1,
                failed: 1,
            },
            CancelOutcome::NothingToCancel,
            CancelOutcome::SessionExpired,
            CancelOutcome::Forbidden,
            CancelOutcome::Unavailable,
            CancelOutcome::Failed {
                code: "bad_gateway".into(),
            },
            CancelOutcome::Unreachable,
        ]
    }

    #[test]
    fn cancel_outcome_takes_its_error_split_from_is_error_and_cannot_drift() {
        // Whole-branch review, I3. `CancelOutcome::is_error` is documented as
        // "what the panel colours on" but had no non-test caller: this mapper
        // hand-classified all 8 variants a second time, and had already
        // drifted on `Cancelled` (see M2). The two must now agree by
        // construction, for every variant, in both directions.
        for outcome in every_cancel_outcome() {
            let is_error = outcome.is_error();
            let mapped = cancel_outcome(Ok(outcome.clone()));
            assert_eq!(
                matches!(mapped, ActionOutcome::Failed { .. }),
                is_error,
                "{outcome:?}: is_error()={is_error} but the panel mapped it to {mapped:?}"
            );
        }
    }

    #[test]
    fn only_the_ambiguous_close_outcomes_are_same_key_retryable() {
        // The set must be identical to `SubmitOutcome::is_same_id_retryable`'s
        // (`order/state.rs:333`) -- Failed, Unreachable, Resumed -- plus an
        // `Err` from the call itself, which from the browser is
        // indistinguishable from a transport failure that DID reach the
        // server. Anything wider replays a key over a request core-api will
        // answer from the prior row; anything narrower leaves the operator
        // with a fresh key over a possibly-live order, which is finding
        // B4-C1 itself.
        let retryable = [
            close_outcome(Ok(SubmitOutcome::Failed {
                code: "bad_gateway".into(),
            })),
            close_outcome(Ok(SubmitOutcome::Unreachable)),
            close_outcome(Ok(SubmitOutcome::Resumed)),
            close_outcome(Err(ServerFnError::new("boom"))),
        ];
        for outcome in &retryable {
            assert!(
                outcome.is_same_key_retryable(),
                "an ambiguous fate must be same-key retryable: {outcome:?}"
            );
        }

        let terminal = [
            close_outcome(Ok(SubmitOutcome::Placed {
                client_order_id: "capy-1".into(),
                broker_order_id: "b-1".into(),
            })),
            close_outcome(Ok(SubmitOutcome::Duplicate {
                client_order_id: "capy-1".into(),
                prior_status: "accepted".into(),
                broker_order_id: None,
            })),
            close_outcome(Ok(SubmitOutcome::Rejected {
                client_order_id: None,
                violations: vec![],
            })),
            close_outcome(Ok(SubmitOutcome::BadClientOrderId {
                message: "malformed".into(),
            })),
            close_outcome(Ok(SubmitOutcome::SessionExpired)),
            close_outcome(Ok(SubmitOutcome::Forbidden)),
            close_outcome(Ok(SubmitOutcome::Unavailable)),
            close_outcome(Ok(SubmitOutcome::Refused {
                code: "nothing_closeable".into(),
            })),
        ];
        for outcome in &terminal {
            assert!(
                !outcome.is_same_key_retryable(),
                "a known fate must NOT be same-key retryable: {outcome:?}"
            );
        }
    }

    #[test]
    fn only_the_ambiguous_cancel_outcomes_are_same_key_retryable() {
        for outcome in every_cancel_outcome() {
            let expected = matches!(
                outcome,
                CancelOutcome::Failed { .. } | CancelOutcome::Unreachable
            );
            let mapped = cancel_outcome(Ok(outcome.clone()));
            assert_eq!(
                mapped.is_same_key_retryable(),
                expected,
                "{outcome:?} mapped to {mapped:?}"
            );
        }
    }

    #[test]
    fn the_ambiguous_close_copy_points_at_the_retry_control_that_exists() {
        // Finding C1's real damage was the COPY: the panel told the operator
        // "Arm it again -- the same key is reused" while arming minted a NEW
        // key and no retry control existed. The instruction must name the
        // control that actually replays the key.
        for outcome in [
            close_outcome(Ok(SubmitOutcome::Failed {
                code: "bad_gateway".into(),
            })),
            close_outcome(Ok(SubmitOutcome::Unreachable)),
            close_outcome(Ok(SubmitOutcome::Resumed)),
        ] {
            let ActionOutcome::Failed { detail, .. } = &outcome else {
                panic!("expected Failed, got {outcome:?}");
            };
            assert!(
                detail.contains("Retry"),
                "an ambiguous close must name the retry control: {detail}"
            );
            assert!(
                !detail.contains("Arm it again"),
                "must not tell the operator to re-arm, which mints a fresh key \
                 for any row but this one: {detail}"
            );
        }
    }

    // -- the confirm-time ledger re-read (live verification, rung 8) --------

    fn armed_close(instrument_id: &str, ledger_qty: &str) -> Armed {
        Armed {
            instrument_id: instrument_id.into(),
            action: RowAction::Close,
            client_order_id: "capy-2b473659-f473-41af-ad44-ee74e7cfd6aa".into(),
            ledger_qty: ledger_qty.into(),
        }
    }

    fn ledger_row(instrument_id: &str, net_qty: &str) -> api::LedgerPositionView {
        api::LedgerPositionView {
            instrument_id: instrument_id.into(),
            net_qty: net_qty.into(),
        }
    }

    #[test]
    fn the_live_verified_stale_close_is_refused_and_never_sent() {
        // Rung 8 of b4-live-verification.md, with its own numbers. Armed at
        // 0.00050125; a real buy filled and the SERVER ledger moved to
        // 0.00100125. The page (and therefore `action::begin`) still read the
        // arm-time figure, so the confirm was accepted and would have sold
        // roughly half the real position while the confirm copy claimed to be
        // closing it. This is the check that now stands between the two.
        let sent = armed_close("BTC-USD.X", "0.00050125");
        let refusal = ledger_recheck(&sent, Ok(vec![ledger_row("BTC-USD.X", "0.00100125")]))
            .expect("a moved ledger must refuse the close");

        let ActionOutcome::Refused { code, detail } = &refusal else {
            panic!("expected Refused, got {refusal:?}");
        };
        assert_eq!(code, "ledger_moved");
        assert!(
            detail.contains("0.00100125") && detail.contains("0.00050125"),
            "the refusal must name BOTH figures so the operator can see what moved: {detail}"
        );
        assert!(
            detail.contains("Nothing was sent"),
            "the operator must know no order was placed: {detail}"
        );
        // Nothing left this process. `Refused` is the variant that says so,
        // and `action::settle` reads it to leave the key store untouched --
        // this attempt is not evidence about any earlier one.
        assert!(!refusal.is_same_key_retryable());
    }

    #[test]
    fn an_unchanged_ledger_lets_the_close_through() {
        // The other direction matters just as much: a guard that refuses
        // everything is a dead button with a green suite. Scale is not a
        // change here either -- `"10"` and `"10.00"` are one position.
        let sent = armed_close("AAPL.US", "10");
        assert!(ledger_recheck(&sent, Ok(vec![ledger_row("AAPL.US", "10")])).is_none());
        assert!(ledger_recheck(&sent, Ok(vec![ledger_row("AAPL.US", "10.00")])).is_none());
        // Other instruments moving is not this row's business.
        assert!(ledger_recheck(
            &sent,
            Ok(vec![ledger_row("AAPL.US", "10"), ledger_row("SPY.US", "4")])
        )
        .is_none());
    }

    #[test]
    fn a_position_that_vanished_from_the_ledger_refuses_the_close() {
        // core-api excludes zero nets, so a position closed out from under the
        // operator simply stops appearing. Fail closed: absent reads as "0",
        // which is a change.
        let sent = armed_close("AAPL.US", "10");
        let refusal =
            ledger_recheck(&sent, Ok(vec![])).expect("a vanished position must refuse the close");
        assert!(matches!(refusal, ActionOutcome::Refused { .. }));
    }

    #[test]
    fn an_unreadable_ledger_refuses_rather_than_assuming_nothing_moved() {
        // `GET /positions/ledger` failing is not evidence the position is
        // unchanged. Nothing has been sent at this point, so refusing costs a
        // re-arm and nothing else.
        let sent = armed_close("AAPL.US", "10");
        let refusal = ledger_recheck(&sent, Err(ServerFnError::new("boom")))
            .expect("an unreadable ledger must refuse the close");
        let ActionOutcome::Refused { code, .. } = &refusal else {
            panic!("expected Refused, got {refusal:?}");
        };
        assert_eq!(code, "ledger_unverified");
        assert!(!refusal.is_same_key_retryable());
    }

    #[test]
    fn a_confirm_time_refusal_leaves_an_ambiguous_close_still_replayable() {
        // ROUTE B of the B4-C1 reopening, across the module boundary: this
        // wires the REAL `ledger_recheck` refusal into the REAL
        // `action::settle`, which is the pair the handler actually composes.
        //
        // A close came back ambiguous (502) under key K. The operator retries;
        // by then a fill has moved the server ledger, so the confirm-time
        // re-read refuses. Nothing was sent by THIS attempt -- but the original
        // close may still be resting at the broker, so K must survive. It did
        // not: the refusal used to be an `Attention`, which overwrote the
        // ambiguous outcome, dropped the Retry control, and let the next Close
        // mint fresh. On a SHORT, `close::closeable_side_qty` is deliberately
        // unclamped by `qty_available`, so two covers each buy the full short
        // and leave the position LONG by the same size and unprotected.
        let mut phase = ActionState::default();
        assert_eq!(
            action::arm(&mut phase, "BTC-USD.X", RowAction::Close, "-0.5"),
            action::ArmOutcome::Armed
        );
        let first = action::begin(&mut phase, "-0.5").expect("confirm");
        let key = first.client_order_id.clone();
        let _ = action::settle(
            &mut phase,
            &key,
            ActionOutcome::Failed {
                code: "bad_gateway".into(),
                detail: "may or may not have reached the broker".into(),
                fate: Fate::Unknown,
            },
        );

        let retried = action::begin(&mut phase, "-0.5").expect("an ambiguous close is retryable");
        assert_eq!(retried.client_order_id, key);
        let refusal = ledger_recheck(&retried, Ok(vec![ledger_row("BTC-USD.X", "-0.25")]))
            .expect("a moved ledger must refuse");
        assert_eq!(
            action::settle(&mut phase, &retried.client_order_id, refusal),
            action::SettleOutcome::Settled
        );

        assert_eq!(
            phase.retryable().map(|a| a.client_order_id.clone()),
            Some(key.clone()),
            "a refusal generated in this browser must not resolve the broker's ambiguity"
        );
        // ...and the operator's next Close carries K rather than minting.
        assert_eq!(
            action::arm(&mut phase, "BTC-USD.X", RowAction::Close, "-0.25"),
            action::ArmOutcome::Armed
        );
        assert_eq!(
            phase.actionable().map(|a| a.client_order_id.clone()),
            Some(key),
            "the next close must replay the key the broker may already hold"
        );
    }

    #[test]
    fn no_refusal_detail_carries_a_server_supplied_string() {
        // Same rule the rest of this panel keeps: the detail is a fixed
        // sentence this app chose plus decimal quantities it already renders
        // verbatim in its own table. A server error message must never reach
        // the screen through this path.
        let sent = armed_close("AAPL.US", "10");
        for refusal in [
            ledger_recheck(
                &sent,
                Err(ServerFnError::new("core-api said something secret")),
            )
            .expect("a refusal"),
            ledger_recheck(&sent, Ok(vec![ledger_row("AAPL.US", "12")])).expect("a refusal"),
        ] {
            let (_, detail) = match &refusal {
                ActionOutcome::Done { detail } => (String::new(), detail.clone()),
                ActionOutcome::Attention { code, detail } => (code.clone(), detail.clone()),
                ActionOutcome::Failed { code, detail, .. } => (code.clone(), detail.clone()),
                ActionOutcome::Refused { code, detail } => (code.clone(), detail.clone()),
            };
            assert!(
                !detail.contains("secret"),
                "a server-supplied string reached the screen: {detail}"
            );
        }
    }
}

/// #230: what a scanner row's link filled, or why it filled nothing. Says
/// plainly that nothing is sent, and what is still the operator's to choose.
#[component]
fn ScanLoadPanel(
    result: Result<OrderDraft, crate::order::from_scan::Refused>,
    on_fill: EventHandler<OrderDraft>,
) -> Element {
    rsx! {
        div { class: "mb-3 rounded-md border border-sky-200 bg-sky-50 p-3 text-sm text-sky-950",
            match result {
                Err(why) => rsx! {
                    p { role: "alert", "From the scanner: {why}. The ticket below is empty." }
                    Link { class: "text-sky-800 underline", to: crate::app::Route::Scanner {}, "Back to the scanner" }
                },
                Ok(draft) => {
                    let side = if draft.side == "sell" { "Sell" } else { "Buy" };
                    let again = draft.clone();
                    rsx! {
                        div { class: "mb-1 flex flex-wrap items-baseline gap-x-4 gap-y-1",
                            span { class: "font-semibold", "From the scanner: {side} {draft.instrument_id}" }
                            span { "Limit {draft.limit_price} (the row's last price on the tick, never a worse one for the side)" }
                            Link { class: "text-xs text-sky-800 underline", to: crate::app::Route::Scanner {}, "Back to the scanner" }
                            button {
                                class: "text-xs text-sky-800 underline",
                                onclick: move |_| on_fill.call(again.clone()),
                                "Fill the ticket again"
                            }
                        }
                        p { class: "text-xs text-sky-800",
                            "This only fills the form. Where the order can carry one it starts as a bracket, with suggested levels filled in from recent volatility. Choose the size, check the protection and its levels, review the order below and submit it yourself; every risk check runs as usual. Extended hours is off, as on every new ticket."
                        }
                        p { class: "mt-1 text-xs text-sky-800",
                            "While the market is open, a buy limit at or above the ask (a sell at or below the bid) is refused as already marketable. A last price often sits on the touch, so check it against the quote."
                        }
                    }
                }
            }
        }
    }
}

/// B9: one trade idea, ready to load into the ticket. The operator picks a
/// dollar amount; the panel turns it into whole shares at the idea's entry
/// and fills the ticket with a limit entry and a bracket at the idea's stop
/// and target. It warns when the live price has left the gate's entry band,
/// or when there is no live price to compare. Nothing here submits.
#[component]
fn IdeaLoadPanel(
    idea: api::IdeaView,
    live: Option<rust_decimal::Decimal>,
    filled: bool,
    on_fill: EventHandler<(String, String, OrderDraft)>,
) -> Element {
    use crate::ideas::load::{self, PriceCheck};
    let mut dollars = use_signal(String::new);
    let choices = use_hook(instrument_choices);
    let levels = load::levels(&idea);
    let side = |long: bool| if long { "Long" } else { "Short" };

    rsx! {
        div { class: "mb-3 rounded-md border border-emerald-200 bg-emerald-50 p-3 text-sm text-emerald-950",
            match levels {
                Err(why) => rsx! {
                    p { role: "alert", "Trade idea for {idea.symbol}: {why}." }
                    Link { class: "text-emerald-800 underline", to: crate::app::Route::IdeaDetail { id: idea.id.clone() }, "Back to the idea" }
                },
                Ok(l) => {
                    let shares = load::shares_for_dollars(&dollars(), l.entry);
                    let check = load::price_check(l.entry, live);
                    let fill_idea = idea.clone();
                    let fill_levels = l.clone();
                    let fill_choices = choices.clone();
                    let shares_ok = shares.ok();
                    rsx! {
                        div { class: "mb-2 flex flex-wrap items-baseline gap-x-4 gap-y-1",
                            span { class: "font-semibold", "Trade idea: {side(l.long)} {idea.symbol}" }
                            span { "Entry {l.entry}" }
                            span { "Stop {l.stop}" }
                            span { "Target {l.target}" }
                            span { class: "text-xs text-emerald-800", "Expires {crate::ideas::utc_minute(&idea.expires_at)}" }
                            Link { class: "text-xs text-emerald-800 underline", to: crate::app::Route::IdeaDetail { id: idea.id.clone() }, "Details" }
                        }
                        match check {
                            PriceCheck::NoLivePrice => rsx! {
                                p { class: "mb-2 rounded bg-amber-100 p-2 text-xs text-amber-900", role: "status",
                                    "No live price for {idea.symbol} on this page. The entry is from the idea's data; check the market before you submit."
                                }
                            },
                            PriceCheck::BeyondBand { live, pct, band } => rsx! {
                                p { class: "mb-2 rounded bg-amber-100 p-2 text-xs text-amber-900", role: "alert",
                                    "The price has moved: live {live} is {pct}% from the entry, beyond the {band}% band the idea was checked against. The idea may be stale."
                                }
                            },
                            PriceCheck::WithinBand { live, pct } => rsx! {
                                p { class: "mb-2 text-xs text-emerald-800", "Live {live} ({pct}% from entry)." }
                            },
                        }
                        div { class: "flex flex-wrap items-end gap-3",
                            label { class: "text-xs font-medium",
                                "Dollars to put in"
                                input {
                                    class: "mt-1 block w-32 rounded-md border border-emerald-300 px-2 py-1 text-sm",
                                    r#type: "text",
                                    inputmode: "decimal",
                                    placeholder: "e.g. 1000",
                                    value: "{dollars()}",
                                    oninput: move |e| dollars.set(e.value()),
                                }
                            }
                            span { class: "pb-1 text-xs",
                                match &shares {
                                    Ok(n) => format!("= {n} shares at {}", l.entry),
                                    Err(why) if !dollars().trim().is_empty() => why.to_string(),
                                    Err(_) => String::new(),
                                }
                            }
                            button {
                                class: "inline-flex min-h-9 items-center rounded-lg bg-brand px-3 text-sm font-semibold text-on-brand hover:opacity-90 disabled:opacity-50",
                                disabled: shares_ok.is_none(),
                                onclick: move |_| {
                                    let draft = load::seed_draft(&fill_idea, &fill_levels, &fill_choices, shares_ok);
                                    on_fill.call((fill_idea.id.clone(), fill_idea.symbol.clone(), draft));
                                },
                                if filled { "Fill the ticket again" } else { "Fill the ticket" }
                            }
                        }
                        p { class: "mt-2 text-xs text-emerald-800",
                            "This only fills the form. Review the order below and submit it yourself; every risk check runs as usual."
                        }
                    }
                }
            }
        }
    }
}
