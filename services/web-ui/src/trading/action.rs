//! The pure state machine behind the positions panel's per-row **Close** and
//! **Cancel-open-orders** affordances. No rsx, no signals, no I/O — every rule
//! that decides whether a real broker call fires is a unit-tested function
//! here, not an inference from a rendered page.
//!
//! **One armed row, owned by the panel.** [`ActionPhase`] is a single value the
//! screen owns, never per-row state. That is what makes "only one row can be
//! armed" true by construction, and it is why a re-sort cannot reattach an arm
//! to a different position: the arm names its instrument, and a row renders its
//! confirm UI only when that name matches.
//!
//! **The idempotency key is minted when a Close is ARMED, not when it is
//! confirmed** (finding B4-C1). A retry after an unknown outcome must reuse the
//! same key so core-api's `ON CONFLICT (client_order_id) DO NOTHING` dedup
//! fires; minting per click is exactly the bug. Cancel-open-orders mints
//! nothing — it places no order, so there is no dedup to key.
//!
//! **The key has to SURVIVE the settlement, or the paragraph above is a lie**
//! (whole-branch review, finding C1). Minting at arm time buys nothing on its
//! own: if [`ActionPhase::Settled`] threw the snapshot away, the only way to
//! act again after an ambiguous failure would be a fresh arm, which mints a
//! *new* key, and the dedup could never fire. So `Settled` carries the whole
//! [`Armed`] snapshot, [`begin`] accepts a `Settled` whose key may still be
//! live and replays the **stored** key, and [`arm`] itself reuses that key
//! whenever it re-arms the same instrument and action over it — from *any*
//! phase, [`ActionPhase::Armed`] included, since a row can be re-armed twice
//! over one unresolved close. This is the same shape
//! `crate::order::state::{SubmitOutcome::is_same_id_retryable, begin_submit}`
//! established one branch earlier for the order ticket; it is deliberately not
//! a second design.
//!
//! **A refusal must not look like a resolution.** The rule above is stated in
//! terms of an *outcome*, and that is not enough: this module also declines
//! confirms itself, before anything is sent, when the ledger figure has moved.
//! Once the panel began re-seeding the ledger, "the figure moved after an
//! ambiguous close" stopped being exotic — it is precisely what a close that
//! *did* reach the broker looks like — and both refusal paths were quietly
//! erasing the key: [`begin`] by collapsing the settled row to
//! [`ActionPhase::Idle`], and [`settle`] by overwriting the ambiguous outcome
//! with the refusal. So the fact is recorded on the key rather than inferred
//! from the latest outcome: [`Armed::key_may_be_live`] is set by a send that
//! came back without an answer, is carried through every re-arm and replay,
//! and is left strictly untouched by a [`ActionOutcome::Refused`]. Nothing was
//! sent, so nothing about the broker's state changed.
//!
//! **Only an ambiguous outcome is replayable.** A rejection, a refusal, or an
//! auth failure placed nothing and is *known* to have placed nothing; replaying
//! it under the same key would hit core-api's duplicate branch and echo the old
//! answer (`core-api/src/submit/http.rs:369-384` — that branch does **not**
//! compare request bodies). Only [`Fate::Unknown`] failures qualify, which is
//! exactly `order::state`'s rule.
//!
//! **A confirm is refused when the ledger quantity moved.** The position a
//! close acts on lives in Postgres, not in this page, and a fill from anywhere
//! — the order ticket above the panel, a bot, another tab — moves it while a
//! row sits armed. Confirming against a number the operator never reviewed is a
//! different trade. Compared as `Decimal`, never as a string, so `"10"` and
//! `"10.00"` are the same position — the same rule `crate::trading::positions`
//! applies to every zero and equality decision.
//!
//! **That rule is enforced twice, because once was not enough.** [`begin`]
//! compares against whatever quantity the caller passes, which is the figure on
//! screen; the live paper run of 2026-07-30 proved that figure comes from a
//! one-shot fetch and cannot move, so the guard never fired (rung 8 of
//! `b4-live-verification.md`). [`still_matches_ledger`] is the second, load-
//! bearing check: the screen re-reads `GET /positions/ledger` from the server
//! after `begin` and before the close is sent, and refuses on a moved — or
//! unreadable — figure. `begin`'s check is kept as the cheap first line and as
//! the fail-closed answer for a row that has vanished from the table entirely.

use std::str::FromStr;

use rust_decimal::Decimal;

/// Which mutating affordance a row offers. Both act account-wide on a
/// single-operator platform (CLAUDE.md #9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowAction {
    /// `POST /positions/{id}/close` — places a real market order.
    Close,
    /// `POST /positions/{id}/cancel-orders` — cancels that instrument's resting
    /// orders. Places nothing.
    CancelOrders,
}

impl RowAction {
    /// Whether this action places an order, and therefore needs a
    /// caller-minted idempotency key.
    fn places_an_order(self) -> bool {
        matches!(self, RowAction::Close)
    }
}

/// A row the operator has armed but not yet confirmed. Carries everything the
/// confirm will send, snapshotted at arm time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Armed {
    pub instrument_id: String,
    pub action: RowAction,
    /// The idempotency key for a [`RowAction::Close`], minted here so a retry
    /// reuses it. **Empty** for [`RowAction::CancelOrders`], which places no
    /// order.
    pub client_order_id: String,
    /// The ledger quantity displayed when the row was armed — the number the
    /// operator actually reviewed, and the one `POST /positions/{id}/close`
    /// will act on (spec finding I3).
    pub ledger_qty: String,
    /// **The broker may already hold an order under `client_order_id`.**
    ///
    /// Set when a send under this key came back without a definite answer, and
    /// carried forward through every later re-arm and replay of the same key.
    /// It is the whole of [`ActionPhase::retryable`] and of
    /// [`ActionPhase::live_key`] — and therefore of [`arm`]'s carry-over rule
    /// and of what [`begin`] will replay — and it exists because a *refusal*
    /// — a confirm this module declined before anything left the browser —
    /// must leave it exactly as it found it: refusing places nothing, so it
    /// can neither create an ambiguity nor resolve one (finding B4-C1, whose
    /// three doors were [`begin`]'s stale branch, [`settle`]'s
    /// [`ActionOutcome::Refused`] arm, and `arm` reading the carry-over from a
    /// phase test that could not see an already-armed row).
    ///
    /// `false` on a freshly minted key: nothing has been sent under it, so
    /// there is nothing for a dedup to collide with and re-minting is free.
    pub key_may_be_live: bool,
}

/// Whether a failed action's effect on the broker is known.
///
/// This is the whole of [`ActionOutcome::is_same_key_retryable`], and it is
/// `crate::order::state::SubmitOutcome::is_same_id_retryable`'s rule wearing a
/// different hat: that function answers "is this one of `Failed` /
/// `Unreachable` / `Resumed`?", which is precisely "is the order's fate
/// unknown?". The mappers in `crate::screens::trading` translate each wire
/// outcome into one of these two, so the rule is decided once per wire variant
/// in an exhaustive match rather than re-derived from a `code` string here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fate {
    /// The action provably placed nothing: a risk rejection, a 409 refusal, a
    /// 401/403, a malformed-id refusal that never left this process. Re-arming
    /// mints a fresh key, which is correct — there is no prior submission for
    /// a key to collide with.
    Known,
    /// The action may or may not have reached the broker: a 5xx, a transport
    /// failure, a resumed-after-reload submission. **Only a same-key replay is
    /// safe**; a fresh key here is finding B4-C1 — on a SHORT, a second full
    /// cover flips the position long with no protective legs.
    Unknown,
    /// The far side **would not look at this order at all** — a 401, a 403, a
    /// disarmed deployment. Refused before core-api's dedup is consulted.
    ///
    /// B4-BL5. This is not [`Fate::Known`], and the difference only shows up on
    /// a *replay*. `Known` means "we asked, and it definitively placed
    /// nothing", which resolves the key. This means "we never got to ask", so
    /// it is evidence about the session or the deployment and says **nothing**
    /// about the ambiguous send that made the key live in the first place.
    /// Treating it as `Known` cleared `key_may_be_live` and let the next Close
    /// mint fresh over a key that might still be resting at the broker — B4-C1
    /// through yet another door.
    ///
    /// Like [`ActionOutcome::Refused`], it leaves the key's liveness exactly as
    /// it found it.
    NotAttempted,
}

/// What the operator's action ultimately did. Rendered beside the row and never
/// auto-dismissed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionOutcome {
    /// Succeeded and needs no further operator attention. `detail` may still
    /// carry a plain fact worth showing (a cancel's count); it is never a
    /// warning, and never a server-supplied string.
    Done { detail: String },
    /// Resolved without placing a second or unintended order, but with
    /// something the operator must read — a partial cancel, a duplicate, a
    /// broker refusal. **Not a success in the "it did what you asked" sense**
    /// (a 409 "nothing closeable" closed nothing), and not a failure to
    /// retry either: the action's fate is known, and a same-key replay would
    /// only return this same answer. `code` is a stable identifier, never an
    /// interpolated server error string.
    Attention { code: String, detail: String },
    /// Failed. `fate` says whether the broker may nonetheless have received
    /// it, and therefore whether a same-key retry is the right move — see
    /// [`Fate`].
    Failed {
        code: String,
        detail: String,
        fate: Fate,
    },
    /// **Nothing left this process.** The confirm was declined client-side —
    /// today by `crate::screens::trading::ledger_recheck`, when the
    /// authoritative ledger no longer matches the figure the operator
    /// reviewed, or cannot be read at all.
    ///
    /// A distinct variant rather than an [`ActionOutcome::Attention`] with a
    /// telling `code`, because [`settle`] has to *decide* on it: a refusal is
    /// the one outcome that must leave [`Armed::key_may_be_live`] untouched.
    /// Folding it into `Attention` made a refusal clear the flag, which threw
    /// away the key of a still-unresolved close and let the next Close mint a
    /// fresh one — finding B4-C1 through a second door.
    Refused { code: String, detail: String },
}

impl ActionOutcome {
    /// Whether replaying the **byte-identical** request under the **same** key
    /// is the right move.
    ///
    /// True only where the action's fate is genuinely unknown. Modelled on
    /// `crate::order::state::SubmitOutcome::is_same_id_retryable`, and for its
    /// reasons: a rejection is not retryable, because the same key would hit
    /// core-api's duplicate branch and return the *old* answer; a success is
    /// obviously not retryable.
    ///
    /// **This is a property of the answer, not of the key.** A
    /// [`ActionOutcome::Refused`] is not an answer at all — nothing was sent —
    /// so it reads `false` here, and [`settle`] deliberately does *not* let it
    /// overwrite [`Armed::key_may_be_live`]. Whether the panel offers a
    /// same-key retry is [`ActionPhase::retryable`]'s question, and that one
    /// reads the key's flag.
    pub fn is_same_key_retryable(&self) -> bool {
        matches!(
            self,
            ActionOutcome::Failed {
                fate: Fate::Unknown,
                ..
            }
        )
    }
}

/// The panel's single action phase.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ActionPhase {
    /// Nothing armed.
    #[default]
    Idle,
    /// One row armed, awaiting confirm or disarm.
    Armed(Armed),
    /// A broker call is in flight for this row. No other row may be armed and
    /// this one may not be re-confirmed.
    InFlight(Armed),
    /// The call finished. The outcome stays on screen until the operator arms
    /// something else.
    ///
    /// **Carries the whole [`Armed`] snapshot, not just an id** (finding C1).
    /// The key lives here or a same-key retry is impossible; see the module
    /// doc. Mirrors `crate::order::state::TicketPhase::Settled`, which carries
    /// its `ReviewedOrder` forward for exactly this reason.
    Settled {
        armed: Armed,
        outcome: ActionOutcome,
    },
}

impl ActionPhase {
    /// The row currently armed or in flight, if any. The panel uses this to
    /// decide which row renders its confirm UI.
    pub fn active(&self) -> Option<&Armed> {
        match self {
            ActionPhase::Armed(a) | ActionPhase::InFlight(a) => Some(a),
            _ => None,
        }
    }

    /// The settled row whose key a same-key replay is valid for, if any. The
    /// panel renders its "Retry (same key)" control on this and nothing else,
    /// and [`begin`] replays this and nothing else.
    ///
    /// **Keyed on [`Armed::key_may_be_live`], not on the settled outcome.**
    /// The two agree everywhere except on a [`ActionOutcome::Refused`], which
    /// is exactly the case that matters: a refusal replaced an ambiguous
    /// outcome without sending anything, and asking the *outcome* there would
    /// answer "not retryable" about a key the broker may well be holding.
    ///
    /// **Not the same question as [`ActionPhase::live_key`]**, which is what
    /// [`arm`] carries a key over from. This one is scoped to `Settled`
    /// because a *replay* only makes sense once the previous call has
    /// finished; the key can be live in [`ActionPhase::Armed`] too, and
    /// sourcing `arm`'s carry-over from here was a third door onto B4-C1.
    pub fn retryable(&self) -> Option<&Armed> {
        match self {
            ActionPhase::Settled { armed, .. } if armed.key_may_be_live => Some(armed),
            _ => None,
        }
    }

    /// The snapshot whose `client_order_id` **the broker may already be
    /// holding**, whatever phase the row is in — the fact [`arm`] must consult
    /// before it mints.
    ///
    /// [`ActionPhase::retryable`] answers a narrower question ("may this row
    /// be replayed *now*?") and was doing this job by accident. It matches
    /// only [`ActionPhase::Settled`], so a row that had already been re-armed
    /// over an ambiguous close — phase [`ActionPhase::Armed`], key carried,
    /// `key_may_be_live` set — offered no carry-over at all, and pressing
    /// Close on it minted fresh. That is reachable through the panel's own
    /// copy: when a fill moves the ledger under an armed row, the confirm is
    /// disabled with a note reading "arm it again to act on the new figure",
    /// and doing exactly that used to discard the key. Finding B4-C1, third
    /// door.
    ///
    /// [`ActionPhase::InFlight`] is included because the statement is *true*
    /// there — a call is outstanding under that key, which is the most live a
    /// key ever gets — not because `arm` can observe it: `arm` refuses
    /// in-flight as its first statement, so that arm is unreachable from
    /// there. Matching it explicitly rather than falling through a `_` keeps
    /// this an exhaustive statement about the key.
    pub fn live_key(&self) -> Option<&Armed> {
        match self {
            ActionPhase::Armed(a) | ActionPhase::InFlight(a) => a.key_may_be_live.then_some(a),
            ActionPhase::Settled { armed, .. } => armed.key_may_be_live.then_some(armed),
            ActionPhase::Idle => None,
        }
    }

    /// The row [`begin`] would actually send: an armed row, or a settled row
    /// whose [`Armed::key_may_be_live`] is set. **Kept in step with `begin`'s
    /// own accepted set by construction** — callers use this to look up the
    /// live ledger quantity to hand `begin`, and a disagreement between the
    /// two would mean the staleness check compares against the wrong row.
    pub fn actionable(&self) -> Option<&Armed> {
        match self {
            ActionPhase::Armed(a) => Some(a),
            _ => self.retryable(),
        }
    }

    /// True while a broker call is outstanding. Every control on the panel is
    /// disabled on this.
    pub fn is_in_flight(&self) -> bool {
        matches!(self, ActionPhase::InFlight(_))
    }
}

/// Result of [`arm`].
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArmOutcome {
    Armed,
    /// Refused: a call is in flight. Arming would strand the response.
    RefusedInFlight,
}

/// Result of [`disarm`].
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisarmOutcome {
    Disarmed,
    /// Refused: a call is in flight, and there is nothing to cancel
    /// client-side once the broker has the request.
    RefusedInFlight,
}

/// Result of [`settle`].
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettleOutcome {
    Settled,
    /// The response did not belong to the call in flight — a late response
    /// from a superseded action. Dropped without touching the phase.
    Ignored,
}

/// Arm a row. Replaces any existing arm, so only one row is ever armed.
///
/// Mints the idempotency key for a [`RowAction::Close`]. Refuses while a call
/// is in flight.
///
/// **Except over a key the broker may already hold** (finding C1): if the
/// phase's [`ActionPhase::live_key`] names the *same* instrument and the
/// *same* action, that key is carried over rather than reminted. Minting there
/// is the bug itself — the panel renders an ordinary "Close" button beside the
/// settled row's "Retry (same key)" control, and pressing the former after a
/// 502 must not be able to place a second live order just because it was the
/// nearer button.
///
/// **Sourced from the key, not from the phase.** This used to read
/// [`ActionPhase::retryable`], which matches only [`ActionPhase::Settled`], so
/// re-arming a row that was *already* [`ActionPhase::Armed`] with a carried-
/// over live key minted fresh — B4-C1 through a third door, and the one the
/// panel's own "arm it again to act on the new figure" copy walks the operator
/// into after a fill moves the ledger under an armed row.
///
/// A *different* instrument, or the other action on the same instrument, is a
/// different intent and mints fresh — as does any re-arm over a key nothing was
/// ever sent under (a [`Fate::Known`] outcome, or a fresh arm), where there is
/// no prior submission for a key to collide with.
pub fn arm(
    phase: &mut ActionPhase,
    instrument_id: &str,
    action: RowAction,
    ledger_qty: &str,
) -> ArmOutcome {
    if phase.is_in_flight() {
        return ArmOutcome::RefusedInFlight;
    }
    let carried_over = phase
        .live_key()
        .filter(|a| a.instrument_id == instrument_id && a.action == action)
        .map(|a| a.client_order_id.clone());
    // A carried-over key stays flagged live: the send that made it ambiguous
    // has not been resolved by re-arming the row.
    let (client_order_id, key_may_be_live) = match carried_over {
        Some(key) => (key, true),
        None if action.places_an_order() => (crate::order::id::new_client_order_id(), false),
        None => (String::new(), false),
    };
    *phase = ActionPhase::Armed(Armed {
        instrument_id: instrument_id.to_string(),
        action,
        client_order_id,
        ledger_qty: ledger_qty.to_string(),
        key_may_be_live,
    });
    ArmOutcome::Armed
}

/// Disarm, discarding the minted key. Refuses while a call is in flight.
pub fn disarm(phase: &mut ActionPhase) -> DisarmOutcome {
    if phase.is_in_flight() {
        return DisarmOutcome::RefusedInFlight;
    }
    *phase = ActionPhase::Idle;
    DisarmOutcome::Disarmed
}

/// Confirm the armed row: the synchronous, atomic guard that moves the phase to
/// [`ActionPhase::InFlight`] and hands back the snapshot to send.
///
/// **Must be the first statement of the confirm handler**, before any `.await`
/// or `spawn` — Dioxus polls an async handler once synchronously
/// (`dioxus-core-0.7.9/src/events.rs:336-348`) and a signal write lands
/// immediately (`dioxus-signals-0.7.9/src/signal.rs:440`), so a second
/// same-frame confirm really does observe `InFlight` and is refused.
///
/// Accepts two phases, and only two:
///
/// - [`ActionPhase::Armed`] — the ordinary confirm.
/// - [`ActionPhase::Settled`] whose [`Armed::key_may_be_live`] is set — **the
///   one sanctioned key reuse** (finding C1). Note the flag, not
///   [`ActionOutcome::is_same_key_retryable`]: the two differ on exactly the
///   case that matters, a [`ActionOutcome::Refused`] settled over an earlier
///   ambiguity, where the outcome says "not retryable" about a key the broker
///   may well be holding. It replays the exact stored [`Armed`], and
///   therefore the exact same `client_order_id`, which is what makes
///   core-api's duplicate branch fire instead of placing a second live order.
///   Modelled directly on `crate::order::state::begin_submit`'s `Settled` arm.
///
/// Returns `None` when the phase is neither of those, when a call is already
/// in flight, or when `current_ledger_qty` no longer matches the quantity in
/// the snapshot. That staleness guard applies to the retry path too, and it is
/// what keeps a reused key honest: core-api's duplicate branch does **not**
/// compare request bodies (`submit/http.rs:369-384`), so this module must
/// guarantee a reused key only ever replays the same intent against the same
/// reviewed figure. Send the returned [`Armed`]; never re-read the row.
///
/// **A staleness refusal disarms only when there is nothing to lose by it.**
/// It used to disarm unconditionally, which was harmless only for as long as
/// the figure it compares against could not move — once the panel started
/// re-seeding the ledger, "the ledger moved after an ambiguous close" became
/// the *modal* case, and collapsing to [`ActionPhase::Idle`] there destroyed
/// the [`ActionPhase::Settled`] holding the key of a close that may still be
/// resting at the broker. The next Close then minted a fresh key and, on a
/// SHORT, a second full cover flips the position long and unprotected: finding
/// B4-C1 exactly. So a snapshot whose [`Armed::key_may_be_live`] is set is
/// refused **without** being disarmed, and the operator's way forward is the
/// row's own Close button, which [`arm`] carries the key over into.
pub fn begin(phase: &mut ActionPhase, current_ledger_qty: &str) -> Option<Armed> {
    let armed = match phase {
        ActionPhase::Armed(a) => a.clone(),
        ActionPhase::Settled { armed, .. } if armed.key_may_be_live => armed.clone(),
        _ => return None,
    };
    if !same_quantity(&armed.ledger_qty, current_ledger_qty) {
        // The number moved out from under the operator. Refuse — always — so
        // they must look at the new figure before acting on it. Disarm too,
        // but only where that throws away a key nothing was ever sent under.
        if !armed.key_may_be_live {
            *phase = ActionPhase::Idle;
        }
        return None;
    }
    *phase = ActionPhase::InFlight(armed.clone());
    Some(armed)
}

/// The confirm-time re-check that makes the staleness guard **reachable**.
///
/// [`begin`]'s own staleness check is only as good as the number handed to it,
/// and the panel hands it the figure on screen. That figure comes from a
/// one-shot `use_resource(api::ledger_positions)` fetch, so before this
/// function existed it was frozen for the lifetime of the page mount and the
/// guard could not fire at all: on the live paper run of 2026-07-30 the
/// operator armed a Close at `0.00050125`, a real fill moved the server ledger
/// to `0.00100125`, and the screen — and therefore the guard — still read the
/// arm-time figure, with Confirm enabled and no stale note
/// (`.superpowers/sdd/2026-07-30-sp3-branch4-close-cancel/b4-live-verification.md`,
/// rung 8).
///
/// So the screen re-reads `GET /positions/ledger` **authoritatively** and asks
/// this function whether the snapshot still describes the position. The re-read
/// happens *after* [`begin`] — `begin` must stay the synchronous, same-frame
/// double-confirm guard, so nothing may `.await` ahead of it — and *before* the
/// close is actually sent. A refusal therefore settles an [`ActionPhase::
/// InFlight`] that never reached the broker, rather than disarming: nothing was
/// placed, and the operator must be told which figure they were saved from. It
/// settles as an [`ActionOutcome::Refused`], which is what stops [`settle`]
/// reading "this attempt placed nothing" as "the *previous* attempt placed
/// nothing" and clearing [`Armed::key_may_be_live`].
///
/// `fresh` is `None` when the ledger could not be read at all. That is a
/// refusal, not a pass — an unverifiable figure is exactly the case this guard
/// exists for, and since nothing has been sent yet, refusing costs nothing.
#[must_use]
pub fn still_matches_ledger(sent: &Armed, fresh: Option<&str>) -> bool {
    match fresh {
        Some(current) => same_quantity(&sent.ledger_qty, current),
        // Fail closed. "We could not read the position" is not "the position
        // is unchanged".
        None => false,
    }
}

/// Record the outcome of the in-flight call, **matched on the key actually
/// sent**. A response whose key is not the one in flight is a late response
/// from a superseded action and is dropped without touching the phase.
///
/// For a [`RowAction::CancelOrders`] the key is the empty string (nothing is
/// minted), which still matches correctly because only one call is ever in
/// flight.
///
/// **A real answer decides [`Armed::key_may_be_live`]; a
/// [`ActionOutcome::Refused`] leaves it alone.** That asymmetry is the second
/// half of the B4-C1 fix: a refusal is generated in this browser before the
/// close is sent, so it says nothing whatever about what the broker holds. Had
/// it been allowed to overwrite the flag, an ambiguous close followed by a
/// staleness refusal would have looked exactly like a resolved one, the Retry
/// control would have vanished, and the next Close would have minted fresh.
pub fn settle(phase: &mut ActionPhase, sent_key: &str, outcome: ActionOutcome) -> SettleOutcome {
    let ActionPhase::InFlight(armed) = phase else {
        return SettleOutcome::Ignored;
    };
    if armed.client_order_id != sent_key {
        return SettleOutcome::Ignored;
    }
    // The WHOLE snapshot, key included -- see the module doc. Dropping it here
    // is finding C1.
    let mut armed = armed.clone();
    // Exhaustive on purpose. A `!matches!(…, Refused { .. })` guard would let a
    // future variant default into "this is an answer" and silently clear the
    // flag -- the same discipline `screens::trading`'s `close_outcome` /
    // `cancel_outcome` mappers refuse to relax for exactly this reason.
    armed.key_may_be_live = match &outcome {
        // B4-BL5. The far side would not look at this order (401/403/disarmed),
        // so it answered about the SESSION, not about the order. On a replay of
        // a carried-over key that is not evidence the original send resolved --
        // leave the flag exactly as found, like `Refused` below.
        ActionOutcome::Failed {
            fate: Fate::NotAttempted,
            ..
        } => armed.key_may_be_live,
        // A real answer from the far side decides it.
        ActionOutcome::Done { .. }
        | ActionOutcome::Attention { .. }
        | ActionOutcome::Failed { .. } => outcome.is_same_key_retryable(),
        // Nothing left this browser, so nothing about the broker's state
        // changed: leave the flag exactly as found.
        ActionOutcome::Refused { .. } => armed.key_may_be_live,
    };
    *phase = ActionPhase::Settled { armed, outcome };
    SettleOutcome::Settled
}

/// Whether two wire quantities denote the same position. Compared as
/// `Decimal`, so `"10"` and `"10.00"` agree.
///
/// Two values that cannot both be parsed fall back to an exact string compare:
/// an unreadable quantity is *unknown*, and treating unknown-vs-unknown as
/// "changed" would refuse every confirm on a row whose figure we cannot read,
/// while treating it as "same" would let a genuinely different unreadable value
/// through. Exact equality is the only defensible answer for that case.
fn same_quantity(armed: &str, current: &str) -> bool {
    match (
        Decimal::from_str(armed.trim()),
        Decimal::from_str(current.trim()),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => armed == current,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn armed_close(phase: &mut ActionPhase) -> String {
        armed_close_at(phase, "10")
    }

    /// Arm the same row against a DIFFERENT reviewed figure — what the
    /// operator does after a staleness refusal tells them the ledger moved.
    fn armed_close_at(phase: &mut ActionPhase, ledger_qty: &str) -> String {
        let out = arm(phase, "AAPL.US", RowAction::Close, ledger_qty);
        assert_eq!(out, ArmOutcome::Armed);
        match phase {
            ActionPhase::Armed(a) => a.client_order_id.clone(),
            other => panic!("expected Armed, got {other:?}"),
        }
    }

    fn done() -> ActionOutcome {
        ActionOutcome::Done {
            detail: String::new(),
        }
    }

    /// A failure whose effect on the broker is UNKNOWN — the only kind a
    /// same-key replay is valid for.
    fn ambiguous() -> ActionOutcome {
        ActionOutcome::Failed {
            code: "bad_gateway".into(),
            detail: "may or may not have reached the broker".into(),
            fate: Fate::Unknown,
        }
    }

    /// A confirm this module declined before anything left the browser —
    /// what `screens::trading::ledger_recheck` produces on a moved or
    /// unreadable ledger.
    fn refused() -> ActionOutcome {
        ActionOutcome::Refused {
            code: "ledger_moved".into(),
            detail: "Nothing was sent.".into(),
        }
    }

    /// A failure that provably placed nothing.
    fn terminal() -> ActionOutcome {
        ActionOutcome::Failed {
            code: "rejected".into(),
            detail: "the risk engine refused it".into(),
            fate: Fate::Known,
        }
    }

    /// Drive one row all the way to `Settled` with `outcome`, returning the key
    /// that was actually sent.
    fn settled_close(phase: &mut ActionPhase, outcome: ActionOutcome) -> String {
        armed_close(phase);
        let sent = begin(phase, "10").expect("confirm");
        assert_eq!(
            settle(phase, &sent.client_order_id, outcome),
            SettleOutcome::Settled
        );
        sent.client_order_id
    }

    #[test]
    fn arming_a_row_mints_an_idempotency_key_once() {
        let mut phase = ActionPhase::Idle;
        let key = armed_close(&mut phase);
        assert!(
            key.starts_with("capy-"),
            "close must carry a client-minted key: {key}"
        );
    }

    #[test]
    fn confirming_reuses_the_key_minted_at_arm_time() {
        // Finding B4-C1: minting at confirm would produce a NEW key per
        // click, so a retry after an unknown outcome would place a SECOND
        // live order.
        let mut phase = ActionPhase::Idle;
        let armed_key = armed_close(&mut phase);
        let sent = begin(&mut phase, "10").expect("begin must accept an unchanged row");
        assert_eq!(sent.client_order_id, armed_key);
    }

    #[test]
    fn arming_a_second_row_replaces_the_first_so_only_one_is_ever_armed() {
        // The spec's requirement: a single arm at the panel, not per-row
        // state, so a re-sort cannot leave a stale armed row behind.
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        assert_eq!(
            arm(&mut phase, "BTC-USD.X", RowAction::Close, "0.5"),
            ArmOutcome::Armed
        );
        match &phase {
            ActionPhase::Armed(a) => assert_eq!(a.instrument_id, "BTC-USD.X"),
            other => panic!("expected Armed, got {other:?}"),
        }
    }

    #[test]
    fn the_two_actions_on_one_instrument_are_distinct_arms() {
        let mut phase = ActionPhase::Idle;
        let _ = arm(&mut phase, "AAPL.US", RowAction::Close, "10");
        let _ = arm(&mut phase, "AAPL.US", RowAction::CancelOrders, "10");
        match &phase {
            ActionPhase::Armed(a) => assert_eq!(a.action, RowAction::CancelOrders),
            other => panic!("expected Armed, got {other:?}"),
        }
    }

    #[test]
    fn begin_refuses_when_the_ledger_quantity_changed_since_arming() {
        // Rows re-render live from the websocket. Confirming against a
        // number the operator never reviewed is a different trade -- refuse,
        // and disarm so they must look again.
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        assert!(
            begin(&mut phase, "12").is_none(),
            "a changed ledger qty must refuse the confirm"
        );
        assert_eq!(phase, ActionPhase::Idle);
    }

    #[test]
    fn a_ledger_quantity_that_differs_only_in_scale_is_not_a_change() {
        // "10" and "10.00" are the same position. A string compare here
        // would refuse every crypto confirm -- the same wolf-crying the
        // positions merge already avoids.
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        assert!(begin(&mut phase, "10.00").is_some());
    }

    #[test]
    fn begin_is_a_synchronous_atomic_guard_against_a_second_confirm() {
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        assert!(begin(&mut phase, "10").is_some());
        assert!(
            begin(&mut phase, "10").is_none(),
            "a second confirm in the same frame must be refused"
        );
    }

    #[test]
    fn arming_and_disarming_are_both_refused_while_in_flight() {
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        begin(&mut phase, "10").expect("first confirm");
        assert_eq!(
            arm(&mut phase, "BTC-USD.X", RowAction::Close, "0.5"),
            ArmOutcome::RefusedInFlight
        );
        assert_eq!(disarm(&mut phase), DisarmOutcome::RefusedInFlight);
    }

    /// **B4-BL5.** A 401/403/disarmed answer arrives *before* core-api's dedup
    /// is consulted, so it is evidence about the session, not about the
    /// ambiguous send that made this key live. Settling one must leave
    /// `key_may_be_live` set, so the next Close still replays the same key
    /// rather than minting a fresh one over an order that may be resting at
    /// the broker.
    #[test]
    fn a_pre_dedup_refusal_on_a_replay_does_not_resolve_a_live_key() {
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        let sent = begin(&mut phase, "10").expect("confirm");

        // An ambiguous send makes the key live.
        assert_eq!(
            settle(
                &mut phase,
                &sent.client_order_id,
                ActionOutcome::Failed {
                    code: "bad_gateway".into(),
                    detail: String::new(),
                    fate: Fate::Unknown,
                },
            ),
            SettleOutcome::Settled
        );
        let live = phase.live_key().expect("ambiguity must leave a live key");
        let key = live.client_order_id.clone();
        assert!(live.key_may_be_live);

        // The operator retries the SAME key and the session has expired.
        let replay = begin(&mut phase, "10").expect("retry");
        assert_eq!(replay.client_order_id, key, "a retry replays the same key");
        assert_eq!(
            settle(
                &mut phase,
                &replay.client_order_id,
                ActionOutcome::Failed {
                    code: "session_expired".into(),
                    detail: String::new(),
                    fate: Fate::NotAttempted,
                },
            ),
            SettleOutcome::Settled
        );

        let after = phase
            .live_key()
            .expect("a pre-dedup refusal must not resolve the key");
        assert_eq!(after.client_order_id, key);
        assert!(
            after.key_may_be_live,
            "the original send is still unresolved: nothing looked at it"
        );
    }

    /// The contrast that makes the variant meaningful: a `Known` answer *did*
    /// come from the far side looking at this order, so it resolves the key.
    #[test]
    fn a_definite_answer_does_resolve_a_live_key() {
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        let sent = begin(&mut phase, "10").expect("confirm");
        assert_eq!(
            settle(
                &mut phase,
                &sent.client_order_id,
                ActionOutcome::Failed {
                    code: "bad_gateway".into(),
                    detail: String::new(),
                    fate: Fate::Unknown,
                },
            ),
            SettleOutcome::Settled
        );
        let replay = begin(&mut phase, "10").expect("retry");
        assert_eq!(
            settle(
                &mut phase,
                &replay.client_order_id,
                ActionOutcome::Failed {
                    code: "rejected".into(),
                    detail: String::new(),
                    fate: Fate::Known,
                },
            ),
            SettleOutcome::Settled
        );
        assert!(
            phase.live_key().is_none(),
            "a definite answer about this order resolves it"
        );
    }

    #[test]
    fn settle_matches_on_the_key_actually_sent() {
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        let sent = begin(&mut phase, "10").expect("confirm");
        assert_eq!(
            settle(&mut phase, &sent.client_order_id, done()),
            SettleOutcome::Settled
        );
    }

    #[test]
    fn a_late_response_from_a_superseded_action_is_ignored() {
        // The whole late-response defense: a response whose key is not the
        // one in flight must never clobber the current phase.
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        let sent = begin(&mut phase, "10").expect("confirm");
        assert_eq!(
            settle(&mut phase, &sent.client_order_id, done()),
            SettleOutcome::Settled
        );

        let before = phase.clone();
        assert_eq!(
            settle(
                &mut phase,
                "capy-00000000-0000-0000-0000-000000000000",
                done()
            ),
            SettleOutcome::Ignored
        );
        assert_eq!(phase, before, "an ignored settle must not mutate the phase");
    }

    #[test]
    fn a_wrong_key_settle_while_genuinely_in_flight_is_ignored_without_mutation() {
        // Important 1 (Task 2 review). The test above moves the phase to
        // `Settled` before its mismatched-key `settle`, so that second call
        // hits the FIRST guard (`phase` is not `InFlight` at all) and never
        // reaches the `client_order_id != sent_key` comparison. This test
        // exercises that comparison directly: the phase is still genuinely
        // `InFlight` when the wrong key arrives.
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        let sent = begin(&mut phase, "10").expect("confirm");

        let before = phase.clone();
        assert_eq!(
            settle(
                &mut phase,
                "capy-00000000-0000-0000-0000-000000000000",
                done()
            ),
            SettleOutcome::Ignored
        );
        assert_eq!(
            phase, before,
            "a wrong-key settle must not mutate a genuinely in-flight phase"
        );
        assert!(
            matches!(&phase, ActionPhase::InFlight(a) if a.client_order_id == sent.client_order_id)
        );
    }

    #[test]
    fn cancel_orders_does_not_mint_an_order_key() {
        // Cancel-open-orders places no order, so there is no idempotency key
        // to mint. Minting one would imply a dedup that does not exist.
        let mut phase = ActionPhase::Idle;
        let _ = arm(&mut phase, "AAPL.US", RowAction::CancelOrders, "10");
        match &phase {
            ActionPhase::Armed(a) => assert!(a.client_order_id.is_empty()),
            other => panic!("expected Armed, got {other:?}"),
        }
    }

    #[test]
    fn settling_leaves_the_outcome_addressable_to_its_row() {
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        let sent = begin(&mut phase, "10").expect("confirm");
        let _ = settle(&mut phase, &sent.client_order_id, done());
        match &phase {
            ActionPhase::Settled { armed, .. } => {
                assert_eq!(armed.instrument_id, "AAPL.US");
                assert_eq!(armed.action, RowAction::Close);
            }
            other => panic!("expected Settled, got {other:?}"),
        }
    }

    #[test]
    fn a_cancel_orders_row_arms_confirms_and_settles_with_an_empty_key() {
        // Minor (Task 2 review). cancel_orders_does_not_mint_an_order_key
        // only checks the armed snapshot; this drives the whole
        // arm -> begin -> settle sequence for RowAction::CancelOrders end to
        // end, since it places no order and therefore settles on the empty
        // key -- a path previously asserted only by a doc comment.
        let mut phase = ActionPhase::Idle;
        assert_eq!(
            arm(&mut phase, "AAPL.US", RowAction::CancelOrders, "10"),
            ArmOutcome::Armed
        );
        let sent = begin(&mut phase, "10").expect("confirm");
        assert_eq!(sent.client_order_id, "");
        assert_eq!(settle(&mut phase, "", done()), SettleOutcome::Settled);
        match &phase {
            ActionPhase::Settled { armed, .. } => {
                assert_eq!(armed.instrument_id, "AAPL.US");
                assert_eq!(armed.action, RowAction::CancelOrders);
            }
            other => panic!("expected Settled, got {other:?}"),
        }
    }

    #[test]
    fn an_unparseable_ledger_quantity_falls_back_to_an_exact_string_compare() {
        // Minor (Task 2 review). same_quantity's fallback branch (neither
        // side, or one side, fails to parse as Decimal) had no coverage.
        // An unreadable armed quantity is "unknown", not "changed": an
        // identical unreadable string must still be accepted...
        let mut phase = ActionPhase::Idle;
        assert_eq!(
            arm(&mut phase, "AAPL.US", RowAction::Close, "not-a-number"),
            ArmOutcome::Armed
        );
        assert!(
            begin(&mut phase, "not-a-number").is_some(),
            "an identical unreadable quantity must not be treated as a change"
        );

        // ...but a DIFFERENT unreadable string must still refuse the confirm,
        // since a decimal compare cannot vouch for it either way.
        let mut phase = ActionPhase::Idle;
        assert_eq!(
            arm(&mut phase, "AAPL.US", RowAction::Close, "not-a-number"),
            ArmOutcome::Armed
        );
        assert!(
            begin(&mut phase, "also-not-a-number").is_none(),
            "two different unreadable quantities must not be treated as unchanged"
        );
        assert_eq!(phase, ActionPhase::Idle);
    }

    // ---- finding C1: the same-key retry ---------------------------------
    //
    // Everything above proves the key is minted ONCE at arm time. None of it
    // proved the key SURVIVES the settlement, which is the only thing that
    // makes "a retry reuses the key" true. These do.

    #[test]
    fn a_settled_phase_keeps_the_key_that_was_sent() {
        // The C1 defect verbatim: `Settled` used to keep only
        // {instrument_id, action, outcome}. With the key discarded, no later
        // call could possibly reuse it.
        let mut phase = ActionPhase::Idle;
        let sent_key = settled_close(&mut phase, ambiguous());
        match &phase {
            ActionPhase::Settled { armed, .. } => assert_eq!(armed.client_order_id, sent_key),
            other => panic!("expected Settled, got {other:?}"),
        }
    }

    #[test]
    fn a_retry_after_an_ambiguous_failure_replays_the_original_key() {
        // THE property of this branch. On a SHORT, a second cover under a
        // FRESH key buys the full short again and flips the position long
        // with no protective legs; core-api's
        // ON CONFLICT (client_order_id) DO NOTHING can only save us if the
        // key is the same one.
        let mut phase = ActionPhase::Idle;
        let sent_key = settled_close(&mut phase, ambiguous());

        let retried = begin(&mut phase, "10").expect("an ambiguous outcome must be retryable");
        assert_eq!(
            retried.client_order_id, sent_key,
            "a retry must replay the ORIGINAL key, not a fresh one"
        );
        assert!(phase.is_in_flight(), "a retry is a real call in flight");
    }

    #[test]
    fn a_terminal_failure_is_not_retryable_and_a_fresh_arm_mints_a_new_key() {
        // A rejection placed nothing and is KNOWN to have placed nothing.
        // Replaying it under the same key would hit core-api's duplicate
        // branch and echo the OLD rejection, hiding whatever changed --
        // `order/state.rs:326-338`'s reasoning, unchanged.
        let mut phase = ActionPhase::Idle;
        let sent_key = settled_close(&mut phase, terminal());

        assert!(
            begin(&mut phase, "10").is_none(),
            "a terminal failure must not be replayable under the same key"
        );
        assert!(phase.retryable().is_none());

        // ...and re-arming it is a genuinely new order intent, so it mints.
        let fresh_key = armed_close(&mut phase);
        assert_ne!(
            fresh_key, sent_key,
            "a fresh arm over a terminal outcome must mint a NEW key"
        );
    }

    #[test]
    fn a_success_is_not_retryable() {
        let mut phase = ActionPhase::Idle;
        let _ = settled_close(&mut phase, done());
        assert!(begin(&mut phase, "10").is_none());
        assert!(phase.retryable().is_none());
    }

    #[test]
    fn an_attention_outcome_is_not_retryable() {
        // A duplicate or a 409 "nothing closeable". The key already did its
        // job, or the server already gave its final answer.
        let mut phase = ActionPhase::Idle;
        let _ = settled_close(
            &mut phase,
            ActionOutcome::Attention {
                code: "duplicate".into(),
                detail: "already submitted".into(),
            },
        );
        assert!(begin(&mut phase, "10").is_none());
        assert!(phase.retryable().is_none());
    }

    #[test]
    fn a_retry_is_refused_when_the_ledger_quantity_moved_but_keeps_the_key() {
        // ROUTE A of the B4-C1 reopening. The staleness guard is what keeps a
        // REUSED key honest -- core-api's duplicate branch does not compare
        // request bodies (`submit/http.rs:369-384`) -- so a moved figure must
        // still refuse. But this branch used to collapse the phase to `Idle`,
        // which was harmless only while the on-screen figure was frozen and
        // could never move. Once the panel began re-seeding the ledger, "the
        // figure moved after an ambiguous close" became the modal case -- it is
        // what a close that actually reached the broker LOOKS like -- and the
        // refusal was destroying the very key the close is keyed on.
        let mut phase = ActionPhase::Idle;
        let sent_key = settled_close(&mut phase, ambiguous());

        assert!(
            begin(&mut phase, "12").is_none(),
            "a moved ledger quantity must refuse the retry"
        );
        assert_eq!(
            phase.retryable().map(|a| a.client_order_id.clone()),
            Some(sent_key.clone()),
            "the refusal must not throw away a key the broker may already hold"
        );

        // ...and the way forward -- the row's own Close button -- carries that
        // key into the new, reviewed figure. Without this, the next close mints
        // fresh while the original may still be resting: on a SHORT, two covers
        // each buy the full short and leave the position LONG and unprotected.
        let re_armed = armed_close_at(&mut phase, "12");
        assert_eq!(
            re_armed, sent_key,
            "re-arming after a refused retry must replay the ORIGINAL key"
        );
        assert!(
            begin(&mut phase, "12").is_some(),
            "the reviewed-again figure must now be sendable"
        );
    }

    #[test]
    fn a_refused_confirm_on_a_never_sent_key_still_disarms() {
        // The other half of the same branch: a key nothing was ever sent under
        // has nothing to protect, so the refusal keeps its original shape --
        // disarm, and make the operator look at the new figure. Leaving a stale
        // armed row up for every refusal would be a worse default.
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        assert!(begin(&mut phase, "12").is_none());
        assert_eq!(phase, ActionPhase::Idle);
    }

    // ---- B4-C1, second door: a refusal is not a resolution ----------------

    #[test]
    fn a_staleness_refusal_after_an_ambiguous_close_keeps_the_key_retryable() {
        // ROUTE B. The confirm-time re-read (`screens::trading::ledger_recheck`)
        // refuses AFTER `begin` has taken the phase to `InFlight`, so the
        // refusal lands through `settle` and used to OVERWRITE the ambiguous
        // outcome. `is_same_key_retryable` then read false, the panel dropped
        // its Retry control, and the next Close minted fresh -- the same
        // key-loss as Route A through a different door.
        let mut phase = ActionPhase::Idle;
        let sent_key = settled_close(&mut phase, ambiguous());

        // The operator retries; the authoritative re-read says the ledger moved.
        let retried = begin(&mut phase, "10").expect("an ambiguous outcome is retryable");
        assert_eq!(retried.client_order_id, sent_key);
        assert_eq!(
            settle(&mut phase, &retried.client_order_id, refused()),
            SettleOutcome::Settled
        );

        assert_eq!(
            phase.retryable().map(|a| a.client_order_id.clone()),
            Some(sent_key.clone()),
            "a refusal places nothing, so it cannot resolve the earlier ambiguity"
        );
        let re_armed = armed_close_at(&mut phase, "12");
        assert_eq!(
            re_armed, sent_key,
            "the next close must still replay the original key"
        );
    }

    #[test]
    fn a_refusal_over_a_never_sent_key_does_not_make_it_retryable() {
        // The flag is preserved, never invented. A confirm refused before its
        // first send has no ambiguity to carry, so no Retry control appears and
        // the next arm is free to mint fresh.
        let mut phase = ActionPhase::Idle;
        let first_key = armed_close(&mut phase);
        let sent = begin(&mut phase, "10").expect("confirm");
        assert_eq!(
            settle(&mut phase, &sent.client_order_id, refused()),
            SettleOutcome::Settled
        );

        assert!(phase.retryable().is_none());
        assert!(begin(&mut phase, "10").is_none());
        assert_ne!(
            armed_close(&mut phase),
            first_key,
            "a key that never left must not be replayed"
        );
    }

    #[test]
    fn a_definite_answer_under_a_carried_over_key_resolves_it() {
        // The flag is sticky across REFUSALS, not across answers. A replay that
        // comes back with a definite answer proves the original never recorded
        // the key (core-api's duplicate branch would have echoed instead), so
        // the ambiguity is over and the next intent must mint fresh.
        let mut phase = ActionPhase::Idle;
        let sent_key = settled_close(&mut phase, ambiguous());
        let retried = begin(&mut phase, "10").expect("retryable");
        let _ = settle(&mut phase, &retried.client_order_id, terminal());

        assert!(
            phase.retryable().is_none(),
            "a terminal answer under the replayed key ends the ambiguity"
        );
        assert_ne!(armed_close(&mut phase), sent_key);
    }

    #[test]
    fn re_arming_the_same_row_over_an_ambiguous_outcome_carries_the_key_over() {
        // The panel renders an ordinary "Close" button beside the settled
        // row's "Retry (same key)" control. Pressing the nearer one must not
        // be able to place a second live order.
        let mut phase = ActionPhase::Idle;
        let sent_key = settled_close(&mut phase, ambiguous());

        let re_armed = armed_close(&mut phase);
        assert_eq!(
            re_armed, sent_key,
            "re-arming the same instrument+action over an ambiguous outcome must NOT remint"
        );
    }

    #[test]
    fn a_different_row_or_action_over_an_ambiguous_outcome_mints_fresh() {
        // Carrying the key over is scoped to the SAME intent. A different
        // instrument is a different order and must get its own key, or the
        // second close would silently dedup against the first and never
        // place.
        let mut phase = ActionPhase::Idle;
        let sent_key = settled_close(&mut phase, ambiguous());
        assert_eq!(
            arm(&mut phase, "BTC-USD.X", RowAction::Close, "0.5"),
            ArmOutcome::Armed
        );
        match &phase {
            ActionPhase::Armed(a) => assert_ne!(a.client_order_id, sent_key),
            other => panic!("expected Armed, got {other:?}"),
        }

        // The other action on the SAME instrument is also a different intent
        // -- and places no order at all, so it must carry no key.
        let mut phase = ActionPhase::Idle;
        let _ = settled_close(&mut phase, ambiguous());
        assert_eq!(
            arm(&mut phase, "AAPL.US", RowAction::CancelOrders, "10"),
            ArmOutcome::Armed
        );
        match &phase {
            ActionPhase::Armed(a) => assert!(a.client_order_id.is_empty()),
            other => panic!("expected Armed, got {other:?}"),
        }
    }

    #[test]
    fn a_preserved_key_is_still_scoped_to_its_own_instrument_action_and_ambiguity() {
        // The three cases that must ALWAYS mint fresh, re-run through the
        // refusal paths that now preserve keys -- preserving a key is only safe
        // while it stays bound to the exact intent it was sent under. A key
        // that leaked onto a different row would silently dedup a genuinely new
        // close into a no-op, which is the opposite failure and just as bad.

        // (1) A different instrument, after a refusal preserved the key.
        let mut phase = ActionPhase::Idle;
        let sent_key = settled_close(&mut phase, ambiguous());
        let retried = begin(&mut phase, "10").expect("retryable");
        let _ = settle(&mut phase, &retried.client_order_id, refused());
        assert_eq!(
            arm(&mut phase, "BTC-USD.X", RowAction::Close, "0.5"),
            ArmOutcome::Armed
        );
        match &phase {
            ActionPhase::Armed(a) => {
                assert_ne!(a.client_order_id, sent_key, "a different instrument mints");
                assert!(!a.key_may_be_live, "a fresh key has never been sent");
            }
            other => panic!("expected Armed, got {other:?}"),
        }

        // (2) The other action on the SAME instrument, likewise -- and it
        //     places no order at all, so it must carry no key.
        let mut phase = ActionPhase::Idle;
        let _ = settled_close(&mut phase, ambiguous());
        let retried = begin(&mut phase, "10").expect("retryable");
        let _ = settle(&mut phase, &retried.client_order_id, refused());
        assert_eq!(
            arm(&mut phase, "AAPL.US", RowAction::CancelOrders, "10"),
            ArmOutcome::Armed
        );
        match &phase {
            ActionPhase::Armed(a) => {
                assert!(a.client_order_id.is_empty());
                assert!(!a.key_may_be_live);
            }
            other => panic!("expected Armed, got {other:?}"),
        }

        // (3) A terminal outcome, via `begin`'s stale branch: nothing was ever
        //     sent under this key, so the refusal disarms and the next arm
        //     mints -- the pre-existing rule, unchanged.
        let mut phase = ActionPhase::Idle;
        let terminal_key = settled_close(&mut phase, terminal());
        assert!(begin(&mut phase, "10").is_none());
        assert_ne!(armed_close(&mut phase), terminal_key);
    }

    // ---- B4-C1, third door: re-arming an ALREADY-ARMED live key -----------

    #[test]
    fn re_arming_a_row_that_is_already_armed_over_a_live_key_does_not_remint() {
        // THE third door, and the panel's own copy walks the operator into it.
        // `arm` used to source its carry-over from `retryable()`, which matches
        // only `Settled` -- so once the operator had pressed Close on a settled
        // ambiguous row (phase `Armed`, key carried, `key_may_be_live` set), a
        // fill landing under it disabled Confirm with the note "arm it again to
        // act on the new figure", and doing exactly that MINTED FRESH. On a
        // SHORT, confirming after that is B4-C1 verbatim: two covers each buy
        // the full short and leave the position long and unprotected.
        let mut phase = ActionPhase::Idle;
        let sent_key = settled_close(&mut phase, ambiguous());

        // The operator's first way forward: the row's own Close. This carry-over
        // already worked -- the phase is `Settled`.
        assert_eq!(armed_close(&mut phase), sent_key);
        assert!(
            matches!(&phase, ActionPhase::Armed(a) if a.key_may_be_live),
            "a carried-over key stays flagged live"
        );

        // A fill lands; the re-seed moves the ledger; the panel disables Confirm
        // and tells the operator to arm again. They press Close a second time --
        // this time from `Armed`, not from `Settled`.
        let re_armed = armed_close_at(&mut phase, "12");
        assert_eq!(
            re_armed, sent_key,
            "re-arming an ALREADY-armed live key must not mint a second key"
        );

        // ...and the key stays live, so the door does not simply move one press
        // further along.
        assert_eq!(armed_close_at(&mut phase, "13"), sent_key);
        let sent = begin(&mut phase, "13").expect("the reviewed-again figure is sendable");
        assert_eq!(sent.client_order_id, sent_key);
    }

    #[test]
    fn a_carry_over_from_an_armed_row_is_still_scoped_to_instrument_action_and_ambiguity() {
        // Widening the carry-over source only stays safe while it stays bound to
        // the exact intent the key was sent under. A key that leaked onto a
        // different row would silently dedup a genuinely new close into a no-op
        // -- the opposite failure, and just as bad. All three must-mint-fresh
        // cases, re-run through the NEW (`Armed`) door.

        // (1) A different instrument, from an armed live key.
        let mut phase = ActionPhase::Idle;
        let sent_key = settled_close(&mut phase, ambiguous());
        assert_eq!(armed_close(&mut phase), sent_key);
        assert_eq!(
            arm(&mut phase, "BTC-USD.X", RowAction::Close, "0.5"),
            ArmOutcome::Armed
        );
        match &phase {
            ActionPhase::Armed(a) => {
                assert_ne!(a.client_order_id, sent_key, "a different instrument mints");
                assert!(!a.key_may_be_live, "a fresh key has never been sent");
            }
            other => panic!("expected Armed, got {other:?}"),
        }

        // (2) The other action on the SAME instrument, from an armed live key --
        //     and it places no order at all, so it must carry no key.
        let mut phase = ActionPhase::Idle;
        let sent_key = settled_close(&mut phase, ambiguous());
        assert_eq!(armed_close(&mut phase), sent_key);
        assert_eq!(
            arm(&mut phase, "AAPL.US", RowAction::CancelOrders, "10"),
            ArmOutcome::Armed
        );
        match &phase {
            ActionPhase::Armed(a) => {
                assert!(a.client_order_id.is_empty());
                assert!(!a.key_may_be_live);
            }
            other => panic!("expected Armed, got {other:?}"),
        }

        // (3) A terminal outcome: the arm over it mints a key nothing has been
        //     sent under, and re-arming that row must keep minting rather than
        //     replay a key core-api would only echo the old rejection for.
        let mut phase = ActionPhase::Idle;
        let terminal_key = settled_close(&mut phase, terminal());
        let first = armed_close(&mut phase);
        assert_ne!(first, terminal_key, "a terminal outcome mints fresh");
        assert_ne!(
            armed_close_at(&mut phase, "12"),
            first,
            "an armed key that was never sent must not be carried over either"
        );
    }

    #[test]
    fn actionable_names_exactly_the_phases_begin_accepts() {
        // The caller reads `actionable()` to look up the live ledger quantity
        // it then hands `begin`. If the two disagreed, the staleness check
        // would compare against the wrong row -- or against nothing, which
        // fails closed into a refusal on a retry that should have been
        // allowed.
        let mut phase = ActionPhase::Idle;
        assert!(phase.actionable().is_none());

        armed_close(&mut phase);
        assert_eq!(
            phase.actionable().map(|a| a.instrument_id.as_str()),
            Some("AAPL.US")
        );

        let sent = begin(&mut phase, "10").expect("confirm");
        assert!(
            phase.actionable().is_none(),
            "nothing is actionable while a call is in flight"
        );

        let _ = settle(&mut phase, &sent.client_order_id, ambiguous());
        assert_eq!(
            phase.actionable().map(|a| a.client_order_id.clone()),
            Some(sent.client_order_id.clone()),
            "a retryable settled row is actionable, carrying the original key"
        );

        let mut phase = ActionPhase::Idle;
        let _ = settled_close(&mut phase, terminal());
        assert!(phase.actionable().is_none());
    }

    #[test]
    fn a_retry_is_refused_while_a_call_is_in_flight() {
        // The `#[must_use]` refusals and the in-flight guard survive the new
        // `Settled` arm: `begin` still only ever moves a NON-in-flight phase.
        let mut phase = ActionPhase::Idle;
        let _ = settled_close(&mut phase, ambiguous());
        assert!(begin(&mut phase, "10").is_some(), "first retry");
        assert!(
            begin(&mut phase, "10").is_none(),
            "a second same-frame retry must be refused"
        );
        assert_eq!(
            arm(&mut phase, "BTC-USD.X", RowAction::Close, "0.5"),
            ArmOutcome::RefusedInFlight
        );
        assert_eq!(disarm(&mut phase), DisarmOutcome::RefusedInFlight);
    }

    // ---- rung 8: the guard's INPUT ---------------------------------------
    //
    // Everything above proves `begin` refuses a moved quantity. None of it
    // proved the caller could ever HAND it a moved quantity -- and live, it
    // could not: the screen's only ledger figure came from a one-shot fetch.
    // These cover the authoritative re-read that closes that hole.

    #[test]
    fn the_live_verified_stale_confirm_is_refused_before_anything_is_sent() {
        // Rung 8 of b4-live-verification.md, verbatim numbers. The operator
        // armed a Close at 0.00050125; a real fill moved the SERVER ledger to
        // 0.00100125; the page still showed -- and still handed `begin` --
        // the arm-time figure, so the confirm was accepted and would have
        // sold roughly half the position while the copy claimed to close it.
        let mut phase = ActionPhase::Idle;
        assert_eq!(
            arm(&mut phase, "BTC-USD.X", RowAction::Close, "0.00050125"),
            ArmOutcome::Armed
        );

        // The screen's frozen figure still agrees, so `begin` accepts -- this
        // is exactly what happened live, and it is why `begin` alone is not
        // the guard.
        let sent = begin(&mut phase, "0.00050125").expect("the stale screen figure passes begin");
        assert!(phase.is_in_flight());

        // The authoritative re-read says otherwise, and that is what decides.
        assert!(
            !still_matches_ledger(&sent, Some("0.00100125")),
            "a doubled server-side position must refuse the close"
        );
    }

    #[test]
    fn a_ledger_that_has_not_moved_still_lets_the_close_through() {
        // The other half: this guard must not refuse an ordinary confirm, or
        // the panel is a dead button. Scale is not a change here either.
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        let sent = begin(&mut phase, "10").expect("confirm");
        assert!(still_matches_ledger(&sent, Some("10")));
        assert!(still_matches_ledger(&sent, Some("10.00")));
    }

    #[test]
    fn an_unreadable_ledger_refuses_rather_than_assuming_nothing_moved() {
        // Fail closed. `GET /positions/ledger` failing is not evidence the
        // position is unchanged, and nothing has been sent yet, so a refusal
        // costs only a re-arm.
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        let sent = begin(&mut phase, "10").expect("confirm");
        assert!(!still_matches_ledger(&sent, None));
    }

    #[test]
    fn a_position_that_has_vanished_from_the_ledger_refuses() {
        // `GET /positions/ledger` excludes zero nets, so a position closed by
        // someone else simply stops appearing. The caller maps that absence to
        // "0" (`positions::ledger_net_qty`), which must read as a change --
        // not as "no information".
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        let sent = begin(&mut phase, "10").expect("confirm");
        assert!(!still_matches_ledger(&sent, Some("0")));
    }

    #[test]
    fn the_re_read_guards_the_same_key_retry_too() {
        // The retry replays a STORED key, and core-api's duplicate branch does
        // not compare request bodies (`submit/http.rs:369-384`). A reused key
        // is only honest if the intent behind it is still the reviewed one.
        let mut phase = ActionPhase::Idle;
        let sent_key = settled_close(&mut phase, ambiguous());
        let retried = begin(&mut phase, "10").expect("an ambiguous outcome is retryable");
        assert_eq!(retried.client_order_id, sent_key);
        assert!(!still_matches_ledger(&retried, Some("12")));
    }

    #[test]
    fn is_same_key_retryable_splits_the_two_fates_and_nothing_else() {
        assert!(ambiguous().is_same_key_retryable());
        assert!(!terminal().is_same_key_retryable());
        assert!(!done().is_same_key_retryable());
        assert!(!ActionOutcome::Attention {
            code: "x".into(),
            detail: String::new()
        }
        .is_same_key_retryable());
    }
}
