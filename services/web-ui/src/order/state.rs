//! The ticket's phase machine, the double-submit guard, and the classifier
//! that turns core-api's responses into one typed outcome.
//!
//! Everything here exists to make one sentence true: **one operator intent
//! produces at most one live order.**
//!
//! # The remint rule
//!
//! [`review`] is the only place a `client_order_id` is minted, and
//! [`crate::order::ticket::OrderDraft`] holds none — so every Editing →
//! Reviewing transition produces a fresh key and no edit can carry a stale one
//! forward. That is not tidiness. `core-api/src/submit/http.rs:392-406` carries
//! a `HAZARD` comment on the `WriteAhead::Duplicate` arm: it echoes the prior
//! row stored for a key **without verifying the replayed request matches it**,
//! so a client that reuses a key across a *changed* order gets a 200 describing
//! the earlier order while its new order is silently never placed. A key may be
//! reused for exactly one thing: a byte-identical retry — see
//! [`SubmitOutcome::is_same_id_retryable`].
//!
//! # The double-submit guard
//!
//! [`begin_submit`] is a **synchronous read-and-set**. Callers run it as the
//! first statement of the confirm handler, before any `.await` or `spawn`. A
//! `disabled:` attribute is not a guard: it only takes effect after a
//! re-render, so two clicks landing in one animation frame both see an enabled
//! button. Dioxus 0.7.9 polls an async event handler once synchronously
//! (`now_or_never`), so only work in that first slice is guaranteed to have
//! happened before a second click can be processed.
//!
//! [`begin_submit`] also returns the [`ReviewedOrder`] **stored in the phase**
//! — never anything re-read from the live draft. Together with disabling every
//! input while reviewing, that is what makes "the operator confirmed exactly
//! what they saw" a property of the code rather than a hope.
//!
//! **Caller contract, part two: no back/edit control while `Submitting`.**
//! Once [`begin_submit`] moves the phase to `Submitting`, no control that
//! calls [`back_to_edit`] may be offered to the operator until [`settle`]
//! moves the phase to `Settled`. Without this, an operator can submit order
//! A, hit back/edit while A is in flight, edit, review (minting a *new* key
//! B), and submit — two live orders with different keys. `back_to_edit`
//! itself refuses and returns [`BackToEditOutcome::RefusedInFlight`] if
//! called during `Submitting`, so this can no longer produce a second order
//! even if the UI layer gets it wrong — but the UI must still not offer the
//! control, since a refused click is a dead button, not a fix.
//!
//! **Caller contract, part three: `review` alone never touches the phase.**
//! [`review`] only mints a snapshot; [`begin_review`] is the sole place that
//! snapshot is allowed to become `Reviewing`, and it refuses the same way
//! `back_to_edit` does while `Submitting`. Without this guard an operator
//! could click Confirm (phase → `Submitting`) and then click "Review order"
//! in the gap before the re-render disables it — a bare `phase.set(...)`
//! would clobber `Submitting` with a fresh `Reviewing`, so the in-flight
//! response resolves to [`SettleOutcome::Ignored`] and a second key can then
//! be confirmed. Same failure mode `back_to_edit` was built to prevent,
//! reached through the *other* door.
//!
//! # Outcomes
//!
//! [`classify_place_response`] is the single place a core-api response body is
//! parsed. Two rules it enforces:
//!
//! - **`200 {"duplicate": true}` is SUCCESS.** It means the write-ahead's
//!   `ON CONFLICT (client_order_id) DO NOTHING` fired: this exact request was
//!   already submitted and **no second order was placed**. That is the
//!   idempotency key doing its job. (The body's `status` field is the *prior*
//!   submission's status and can be `rejected` or `failed`; it is preserved
//!   verbatim so the operator can see which, but the *request* still succeeded.)
//! - **No internal detail crosses.** core-api's generic `{"error": ...}`
//!   envelope embeds server state (`"map: {MapError}"`, `"write_ahead: ..."`,
//!   `"place_order: ..."`) that can name hosts, DSNs and vendor URLs. Only a
//!   fixed code reaches the browser. Violation `message` strings are the
//!   exception and are deliberate: they are operator-facing risk explanations,
//!   rendered as text nodes.

// NOTE: no `use std::str::FromStr;` here. Nothing in this module parses a
// decimal directly — `geometry::parse_money` does it — and an import used only
// by the test module would trip `unused_imports` under `-D warnings` in the
// non-test build. The test module imports it for its own `d()` helper.

use contracts::registry::AssetClass;
use contracts::ws::OrderSide;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::order::geometry::{
    estimated_notional, max_loss, parse_money, recompute, BracketPrices, RecomputedGeometry,
};
use crate::order::id::new_client_order_id;
use crate::order::request::OrderRequest;
use crate::order::ticket::{
    derive_time_in_force, to_request, validate_draft, DerivedTif, DraftIssue, InstrumentChoice,
    OrderDraft,
};

/// A frozen, reviewed order: exactly what will be sent, plus the numbers the
/// review panel derived from it.
///
/// Snapshotted **by value** at the Editing → Reviewing transition and never
/// recomputed from the draft afterwards, so the request that goes to the broker
/// is byte-for-byte the one the operator read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewedOrder {
    /// The request body, including the minted `client_order_id`.
    pub request: OrderRequest,
    /// The effective time in force and any coercion (spec finding I4).
    pub tif: DerivedTif,
    /// Carried so the review panel can explain *why* a coercion happened.
    pub asset_class: AssetClass,
    /// `None` for an order with no bracket or no nameable entry price.
    pub geometry: Option<RecomputedGeometry>,
    /// `qty * entry`. `None` for a notional order or one with no entry price.
    pub estimated_notional: Option<Decimal>,
    /// Loss to the stop for the whole quantity: `risk_per_unit * qty` from
    /// the bracket `geometry`, or, for a lone stop-only leg or post-fill stop
    /// (no take-profit, so no geometry), from `single_stop_risk`. `None` when
    /// the entry price, the stop or the quantity is unknown.
    pub max_loss: Option<Decimal>,
}

/// The one price in the request an operator actually named. `market` orders
/// name none, and no reference price is invented for them — a number on the
/// review panel that no rule derived is exactly the "stated number" this
/// branch refuses to show.
fn entry_price(request: &OrderRequest) -> Option<Decimal> {
    entry_price_of(
        &request.order_type,
        request.limit_price.as_deref(),
        request.stop_price.as_deref(),
    )
}

/// [`entry_price`]'s rule on its parts, so the ticket's suggested levels
/// (`order::levels`) ask from the same price the review panel measures from.
pub fn entry_price_of(
    order_type: &str,
    limit_price: Option<&str>,
    stop_price: Option<&str>,
) -> Option<Decimal> {
    let raw = match order_type {
        "limit" | "stop_limit" => limit_price,
        "stop" => stop_price,
        _ => None,
    }?;
    parse_money(raw)
}

/// Validate a draft, mint a fresh idempotency key, and freeze the result.
///
/// `Err` carries **every** advisory issue, not just the first — see
/// [`validate_draft`].
pub fn review(
    d: &OrderDraft,
    choices: &[InstrumentChoice],
) -> Result<ReviewedOrder, Vec<DraftIssue>> {
    let issues = validate_draft(d, choices);
    if !issues.is_empty() {
        return Err(issues);
    }
    // Validation passed, so the instrument is known.
    let Some(choice) = crate::order::ticket::resolve_choice(choices, &d.instrument_id) else {
        return Err(vec![DraftIssue {
            field: "instrument_id",
            message: "unknown instrument".into(),
        }]);
    };

    let client_order_id = new_client_order_id();
    if !crate::order::id::is_valid_client_order_id(&client_order_id) {
        // Defensive, not actually reachable today: `new_client_order_id`
        // either returns a well-formed id or does not return at all. It
        // calls `Uuid::new_v4()`, which on a missing random source (uuid 1.x
        // getrandom backend) PANICS rather than returning a malformed id --
        // Task 1's WASM spike proved the random source is present in the
        // browser build (see `order::id`'s module doc). So this branch does
        // not guard against that panic; nothing here does, and nothing needs
        // to per Task 1. It exists so that if id minting ever changes to a
        // form that *can* produce a malformed id, review fails as a typed
        // error instead of silently sending a shape core-api's
        // `bad_client_order_id` check would reject anyway.
        return Err(vec![DraftIssue {
            field: "instrument_id",
            message: "could not generate an order id in this browser; \
                      reload the page, and if it persists do not place orders here"
                .into(),
        }]);
    }

    let tif = derive_time_in_force(choice.asset_class, &d.requested_tif);
    // `to_request` derives `time_in_force` internally from `d`'s own
    // instrument, so there is no parameter here through which `tif` (computed
    // just above, purely to carry the coercion into the snapshot for display)
    // could be paired with a mismatched draft. Both derivations read the same
    // `choices`-resolved asset class, so they always agree.
    let Some(request) = to_request(d, choices, client_order_id) else {
        // Only reachable if `instrument_id` stopped resolving between the
        // `validate_draft` check above and here, which `validate_draft`
        // already guards against for an unchanged `d`. Kept as a typed error
        // rather than a panic, per this module's totality requirement.
        return Err(vec![DraftIssue {
            field: "instrument_id",
            message: "unknown instrument".into(),
        }]);
    };

    Ok(build_reviewed(request, tif, choice.asset_class))
}

/// Build a [`ReviewedOrder`] from an already-frozen request: derive its
/// geometry, estimated notional and max loss the same way whether the
/// request just came out of a fresh [`review`] or is being rebuilt from a
/// [`crate::order::persist`] snapshot after a same-tab remount (final
/// whole-branch review, Important 1). Sharing this code path — rather than
/// giving the restore path its own recomputation — is what guarantees a
/// resumed order's numbers are byte-identical to what a fresh review of the
/// same request would have produced, not a second, potentially-drifting copy
/// of the same math.
///
/// Not a validation step: `request` is assumed already valid, either because
/// [`validate_draft`] just passed (the only caller inside this module) or
/// because it is a snapshot that was already reviewed once before (the only
/// caller in `order::persist`).
pub(crate) fn build_reviewed(
    request: OrderRequest,
    tif: DerivedTif,
    asset_class: AssetClass,
) -> ReviewedOrder {
    let entry = entry_price(&request);
    let qty = request.qty.as_deref().and_then(parse_money);
    let geometry = match (
        entry,
        request.take_profit.as_ref(),
        request.stop_loss.as_ref(),
        OrderSide::from_wire(&request.side),
    ) {
        (Some(entry), Some(tp), Some(sl), Some(side)) => {
            match (parse_money(&tp.limit_price), parse_money(&sl.stop_price)) {
                (Some(take_profit), Some(stop_loss)) => Some(recompute(
                    side,
                    &BracketPrices {
                        entry,
                        take_profit,
                        stop_loss,
                    },
                )),
                _ => None,
            }
        }
        _ => None,
    };

    ReviewedOrder {
        estimated_notional: match (qty, entry) {
            (Some(q), Some(e)) => Some(estimated_notional(q, e)),
            _ => None,
        },
        max_loss: match (geometry.as_ref(), qty) {
            (Some(g), Some(q)) => Some(max_loss(g.risk_per_unit, q)),
            // A stop-only leg or a post-fill stop has no take-profit, so no
            // bracket geometry, but the loss to the stop is still knowable
            // when the entry price is (security review, 2026-10-08).
            (None, Some(q)) => single_stop_risk(&request, entry).map(|r| max_loss(r, q)),
            _ => None,
        },
        geometry,
        asset_class,
        tif,
        request,
    }
}

/// Per-unit loss from `entry` to a lone protective stop (a stop-only leg's
/// `stop_loss`, or a post-fill `protective_stop_px`), signed like
/// [`RecomputedGeometry::risk_per_unit`]: negative when the stop sits on the
/// wrong side of the entry. `None` without a known entry or a parseable stop.
pub(crate) fn single_stop_risk(request: &OrderRequest, entry: Option<Decimal>) -> Option<Decimal> {
    let entry = entry?;
    let stop = request
        .stop_loss
        .as_ref()
        .map(|s| s.stop_price.as_str())
        .or(request.protective_stop_px.as_deref())
        .and_then(parse_money)?;
    match OrderSide::from_wire(&request.side)? {
        OrderSide::Buy => entry.checked_sub(stop),
        OrderSide::Sell => stop.checked_sub(entry),
    }
}

/// One risk-engine violation, as echoed in a 422 body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Violation {
    /// One of the `ViolationCode` slugs (`submit/reject.rs::code_str`), or
    /// the literal `bad_client_order_id`.
    pub code: String,
    /// Operator-facing text from the risk engine. Rendered as a **text node**,
    /// never as HTML.
    pub message: String,
}

/// What came back from `POST /orders`, with every internal detail stripped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SubmitOutcome {
    /// 202: accepted and sent to the broker.
    Placed {
        client_order_id: String,
        broker_order_id: String,
    },
    /// 200 `{"duplicate": true}` for an earlier attempt that REACHED the broker:
    /// **no second order was placed**. A success. A duplicate of a `failed`,
    /// `pending` or `rejected` attempt is classified as [`SubmitOutcome::Failed`]
    /// or [`SubmitOutcome::Refused`] instead (#82): nothing is resting for it.
    Duplicate {
        client_order_id: String,
        prior_status: String,
        /// `None` when the prior attempt never reached the broker.
        broker_order_id: Option<String>,
    },
    /// 422 from the risk engine. **Every** violation, never just the first.
    Rejected {
        client_order_id: Option<String>,
        violations: Vec<Violation>,
    },
    /// 422 from the pre-write-ahead `client_order_id` check. This client's own
    /// minting is broken — a bug to escalate, not an order to correct.
    BadClientOrderId { message: String },
    /// 401.
    SessionExpired,
    /// 403 — a CSRF or role refusal. Surfaced explicitly, never swallowed.
    Forbidden,
    /// 404 — trading is disarmed on this deployment, or the route is absent
    /// (spec finding I5: `SUBMIT_ENABLED=false` unmounts the whole router).
    Unavailable,
    /// 400/409 — refused by core-api for a reason carried as a code only.
    Refused { code: String },
    /// 5xx, or a duplicate of an attempt that never reached the broker. The
    /// order **may** have reached the broker: core-api answers 502 when it
    /// cannot confirm either way (`"outcome": "unknown"`, row left pending).
    /// Retry with the identical key -- a `failed` submission is re-sent, a
    /// placed one is recognised, never doubled.
    Failed { code: String },
    /// The server function itself could not reach core-api. Same posture as
    /// [`SubmitOutcome::Failed`]: the request may or may not have landed.
    Unreachable,
    /// Synthesized locally, never returned by [`classify_place_response`]:
    /// this ticket instance was mounted with a [`crate::order::persist`]
    /// snapshot of an order that was `Submitting` when the previous instance
    /// was destroyed (reload, browser back/forward, or a remount) — final
    /// whole-branch review, Important 1. The real response, if any, was never
    /// observed by this instance. Fate is exactly as unknown as
    /// [`SubmitOutcome::Unreachable`] (same-key retry is the only safe move),
    /// but the copy must not claim "could not reach the server" — that may
    /// never have happened; the process that sent the request simply no
    /// longer exists to say what it heard back.
    Resumed,
}

impl SubmitOutcome {
    /// Whether the submission resolved without placing a second order.
    /// [`SubmitOutcome::Duplicate`] counts — that is the idempotency key
    /// working as designed.
    pub fn is_success(&self) -> bool {
        matches!(
            self,
            SubmitOutcome::Placed { .. } | SubmitOutcome::Duplicate { .. }
        )
    }

    /// Whether resending the **identical** request with the **same** key is
    /// the right move.
    ///
    /// Only for outcomes where the order's fate is genuinely unknown. A
    /// rejection is not retryable: the same key would hit the duplicate branch
    /// and return the *old* rejection, hiding whatever the operator just
    /// changed. A success is obviously not retryable.
    pub fn is_same_id_retryable(&self) -> bool {
        matches!(
            self,
            SubmitOutcome::Failed { .. } | SubmitOutcome::Unreachable | SubmitOutcome::Resumed
        )
    }
}

/// Where the ticket is. Each variant that carries a [`ReviewedOrder`] carries
/// the **same** snapshot forward, so nothing can be substituted between the
/// review the operator read and the request that is sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TicketPhase {
    /// Editing the draft. Nothing is minted, nothing is frozen.
    Editing,
    /// A frozen order is on screen for confirmation. Inputs are disabled.
    Reviewing(ReviewedOrder),
    /// In flight. The guard has already fired; no second submission is possible.
    Submitting(ReviewedOrder),
    /// Resolved. The outcome does not auto-dismiss.
    Settled {
        reviewed: ReviewedOrder,
        outcome: SubmitOutcome,
    },
}

/// What [`begin_review`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use = "RefusedInFlight means the phase was NOT moved to Reviewing -- the \
              freshly minted snapshot must be discarded, not treated as live"]
pub enum ReviewOutcome {
    /// The phase is now `Reviewing(reviewed)`.
    Applied,
    /// Refused. The phase was `Submitting` -- an order is already in flight --
    /// and is left **completely unchanged**. Silently applying a review here
    /// would let an operator click "Review order" in the gap between clicking
    /// Confirm and the re-render that disables the ticket's inputs, landing a
    /// freshly minted `client_order_id` into `Reviewing` while the first
    /// key's submission is still outstanding. The in-flight response would
    /// then resolve via [`settle`] to [`SettleOutcome::Ignored`] (the phase is
    /// no longer `Submitting` for that id) and the operator could confirm the
    /// new key -- two live orders. See [`BackToEditOutcome::RefusedInFlight`],
    /// which refuses the same way for the same reason.
    RefusedInFlight,
}

/// Move a freshly reviewed order into `Reviewing`, refusing while a submission
/// is already `Submitting`.
///
/// This is the **only** way `trading.rs` may move the phase to `Reviewing` --
/// see the module doc's "Caller contract, part two". Without this guard, the
/// Editing → Reviewing transition was a bare `phase.set(...)` with no
/// in-flight check, which is exactly the same class of bug `back_to_edit`
/// exists to refuse, reached through a different control.
///
/// `reviewed` is normally the output of [`review`], which mints a fresh
/// `client_order_id` on every call whether or not this function goes on to
/// accept it -- a refusal simply discards that snapshot and its unused key.
pub fn begin_review(phase: &mut TicketPhase, reviewed: ReviewedOrder) -> ReviewOutcome {
    if matches!(phase, TicketPhase::Submitting(_)) {
        return ReviewOutcome::RefusedInFlight;
    }
    *phase = TicketPhase::Reviewing(reviewed);
    ReviewOutcome::Applied
}

/// The synchronous double-submit guard: read the phase and set it in one
/// uninterrupted step, returning the snapshot to send.
///
/// Call this as the **first statement** of the confirm handler, before any
/// `.await` or `spawn`. `None` means "do nothing" — either nothing is under
/// review, a submission is already in flight, or the settled outcome is not
/// one a same-key retry is valid for.
///
/// See the module doc's "Caller contract, part two" for the matching rule on
/// [`back_to_edit`]: once this returns `Some` and the phase is `Submitting`,
/// no back/edit control may be offered until [`settle`] resolves it.
///
/// The `Settled` arm is the **one sanctioned id reuse**: it resends the exact
/// same `ReviewedOrder`, and therefore the exact same `client_order_id`, which
/// is precisely what makes core-api's duplicate branch fire instead of placing
/// a second live order.
pub fn begin_submit(phase: &mut TicketPhase) -> Option<ReviewedOrder> {
    let reviewed = match phase {
        TicketPhase::Reviewing(r) => r.clone(),
        TicketPhase::Settled { reviewed, outcome } if outcome.is_same_id_retryable() => {
            reviewed.clone()
        }
        _ => return None,
    };
    *phase = TicketPhase::Submitting(reviewed.clone());
    Some(reviewed)
}

/// What [`settle`] did with a response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use = "an ignored or mismatched settle response means an order's fate \
              may not be showing on screen -- the caller must decide what to \
              do about that, not drop it"]
pub enum SettleOutcome {
    /// `client_order_id` matched the order in flight; the phase is now
    /// `Settled` with this outcome.
    Applied,
    /// The phase was not `Submitting` at all -- nothing in flight, or the
    /// operator already moved on. Dropped: there is nothing live left to
    /// attach the response to.
    Ignored,
    /// The phase WAS `Submitting`, but for a **different** order than this
    /// response describes. This is the late-response-after-cancel case:
    /// operator submits A, A's `Submitting` ends some other way, operator
    /// submits B; A's late response arrives while B is in flight. Applying it
    /// would mislabel B's phase with A's outcome, and B's own response would
    /// then find the phase already `Settled` and no-op -- B's real fate would
    /// never be shown. The phase is left completely untouched. The caller
    /// should not swallow this silently (log it, or surface a low-key "a
    /// response for a previous order arrived and was ignored" signal), even
    /// though nothing in this module renders UI.
    IgnoredMismatchedId,
}

/// Record the outcome of the submission that is in flight, **if it matches**.
///
/// `client_order_id` is the key of the request this response answers -- the
/// caller always has it, since it is the same key it just sent (the
/// [`ReviewedOrder`] [`begin_submit`] handed back). A no-op unless the phase
/// is `Submitting` for *that same id*: neither a late response arriving after
/// the operator moved on, nor a late response for an order that is no longer
/// the one in flight, can resurrect or mislabel an outcome panel. See
/// [`SettleOutcome`] for what each non-`Applied` case means and why it is not
/// a silent drop.
pub fn settle(
    phase: &mut TicketPhase,
    client_order_id: &str,
    outcome: SubmitOutcome,
) -> SettleOutcome {
    let TicketPhase::Submitting(reviewed) = phase else {
        return SettleOutcome::Ignored;
    };
    if reviewed.request.client_order_id != client_order_id {
        return SettleOutcome::IgnoredMismatchedId;
    }
    *phase = TicketPhase::Settled {
        reviewed: reviewed.clone(),
        outcome,
    };
    SettleOutcome::Applied
}

/// What [`back_to_edit`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use = "RefusedInFlight means the phase was NOT reset -- an in-flight \
              submission is still in flight and the caller must not treat \
              this as having discarded it"]
pub enum BackToEditOutcome {
    /// The phase left `Editing`, `Reviewing`, or `Settled` and is now
    /// `Editing`. (Calling this while already `Editing` is a harmless no-op
    /// that also reports `Discarded`.)
    Discarded,
    /// Refused. The phase was `Submitting` -- an order is in flight -- and is
    /// left **completely unchanged**. See the module doc's "Caller contract,
    /// part two": a back/edit control must not be offered to the operator
    /// during `Submitting` at all; this is the type-level backstop for if one
    /// slips through anyway. Silently succeeding here would let the operator
    /// mint and submit a second key while the first submission is still
    /// outstanding -- two live orders.
    RefusedInFlight,
    /// Refused. The phase is `Settled` with an outcome whose fate is unknown
    /// (`Unreachable`, `Failed`, `Resumed`) and is left unchanged (#81). The
    /// order may have reached the broker; discarding its key here let the next
    /// review mint a fresh one and place a second live order. A same-key retry
    /// is the only way forward, and core-api always resolves it.
    RefusedUnknownFate,
}

/// Whether the ticket holds an order whose fate is unknown: settled on an
/// outcome that may or may not have reached the broker.
pub fn fate_unknown(phase: &TicketPhase) -> bool {
    matches!(phase, TicketPhase::Settled { outcome, .. } if outcome.is_same_id_retryable())
}

/// Whether settling on `outcome` ends the persisted in-flight marker (#81).
/// Only a KNOWN fate does: after an unknown one, a reload must resume into a
/// same-key retry rather than a blank ticket that mints a fresh key.
pub fn clears_in_flight(outcome: &SubmitOutcome) -> bool {
    !outcome.is_same_id_retryable()
}

/// Return to editing, discarding the reviewed snapshot **and its key**. The
/// next review mints a fresh one.
///
/// Refuses while `Submitting` and leaves the phase untouched -- see
/// [`BackToEditOutcome::RefusedInFlight`].
pub fn back_to_edit(phase: &mut TicketPhase) -> BackToEditOutcome {
    if matches!(phase, TicketPhase::Submitting(_)) {
        return BackToEditOutcome::RefusedInFlight;
    }
    if fate_unknown(phase) {
        return BackToEditOutcome::RefusedUnknownFate;
    }
    *phase = TicketPhase::Editing;
    BackToEditOutcome::Discarded
}

/// Turn a `POST /orders` status + body into one typed outcome. The only place
/// a core-api response body is parsed.
///
/// `sent_client_order_id` is the key this response's request was made with
/// (the caller always has it -- it is the id it just sent). It is only used
/// as a fallback for a 202 body that omits or fails to carry `client_order_id`
/// back: see the 202 arm below.
pub fn classify_place_response(
    status: u16,
    body: &str,
    sent_client_order_id: &str,
) -> SubmitOutcome {
    let json: serde_json::Value = serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
    let string_at = |key: &str| json.get(key).and_then(|v| v.as_str()).map(str::to_string);

    match status {
        202 => SubmitOutcome::Placed {
            // A 202 is an acceptance whether or not the body could be read.
            // Downgrading it to a failure would invite a retry the operator
            // does not need and put a lie on screen.
            //
            // The CLIENT minted this key and sent it in the request; the
            // server never invents one, so on any genuine 202 the sent key
            // IS the correct id. Falling back to it (rather than an empty
            // string) keeps the outcome reconcilable against the broker even
            // when the body is unreadable or omits the field.
            client_order_id: string_at("client_order_id")
                .unwrap_or_else(|| sent_client_order_id.to_string()),
            broker_order_id: string_at("broker_order_id").unwrap_or_default(),
        },
        // #82. A duplicate is a success only if the EARLIER attempt reached the
        // broker. Its status says whether it did:
        // - `failed`: the broker holds no order under this key (core-api #78),
        //   so nothing was placed -- and a same-key retry now re-sends it;
        // - `pending`: the first attempt's outcome is still being resolved --
        //   fate unknown, same posture as a 5xx;
        // - `rejected`: the risk engine refused it and a replay only echoes that.
        // Rendering any of these as "Already submitted" told an operator an
        // order existed when none did.
        200 if json.get("duplicate").and_then(|v| v.as_bool()) == Some(true) => {
            match string_at("status").as_deref() {
                Some(prior @ ("failed" | "pending")) => SubmitOutcome::Failed {
                    code: format!("prior_attempt_{prior}"),
                },
                Some("rejected") => SubmitOutcome::Refused {
                    code: "prior_attempt_rejected".into(),
                },
                _ => SubmitOutcome::Duplicate {
                    client_order_id: string_at("client_order_id").unwrap_or_default(),
                    prior_status: string_at("status").unwrap_or_default(),
                    broker_order_id: string_at("broker_order_id"),
                },
            }
        }
        // core-api returns 200 on this route only for the duplicate branch.
        // Anything else is unrecognized, and the order's fate is unknown --
        // same posture as a 5xx, so a same-key retry stays available.
        200 => SubmitOutcome::Failed {
            code: "unexpected_200".into(),
        },
        422 => {
            let violations: Vec<Violation> = json
                .get("violations")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .map(|v| Violation {
                            code: v
                                .get("code")
                                .and_then(|c| c.as_str())
                                .unwrap_or("unknown")
                                .to_string(),
                            message: v
                                .get("message")
                                .and_then(|m| m.as_str())
                                .unwrap_or_default()
                                .to_string(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            if let Some(v) = violations.iter().find(|v| v.code == "bad_client_order_id") {
                return SubmitOutcome::BadClientOrderId {
                    message: v.message.clone(),
                };
            }
            if violations.is_empty() {
                // A 422 we could not parse is still a rejection. Reporting it
                // as "no violations" would render an empty rejection panel.
                return SubmitOutcome::Rejected {
                    client_order_id: string_at("client_order_id"),
                    violations: vec![Violation {
                        code: "unreadable_rejection".into(),
                        message: "The order was rejected, but the reason could not be read.".into(),
                    }],
                };
            }
            SubmitOutcome::Rejected {
                client_order_id: string_at("client_order_id"),
                violations,
            }
        }
        401 => SubmitOutcome::SessionExpired,
        403 => SubmitOutcome::Forbidden,
        404 => SubmitOutcome::Unavailable,
        400 => SubmitOutcome::Refused {
            code: "bad_request".into(),
        },
        409 => SubmitOutcome::Refused {
            code: "conflict".into(),
        },
        502 => SubmitOutcome::Failed {
            code: "bad_gateway".into(),
        },
        s if (500..600).contains(&s) => SubmitOutcome::Failed {
            code: "server_error".into(),
        },
        // Any other status is unrecognized. The safe default is fate-unknown
        // / same-key-retryable (`Failed`), not a refusal that forces a
        // remint: an ingress or proxy in front of core-api can itself emit a
        // 408 or 429 *after* core-api already accepted the order, and
        // reminting for a genuinely-never-reached-the-broker status would
        // then place a second live order. Only add a specific arm above this
        // one for a status you can prove core-api (or something in front of
        // it) only ever returns before the broker call happens.
        _ => SubmitOutcome::Failed {
            code: "unexpected_status".into(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::order::ticket::{instrument_choices, SizeMode};
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).expect("a decimal")
    }

    /// A fixture id used as the "sent" `client_order_id` in
    /// `classify_place_response` tests where the response body already
    /// carries its own id and the fallback parameter is inert.
    const SENT: &str = "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427";

    fn bracket_draft() -> OrderDraft {
        OrderDraft {
            extended_hours: false,
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            order_type: "limit".into(),
            bracket: true,
            stop_only: false,
            post_fill_stop: false,
            size_mode: SizeMode::Qty,
            size: "10".into(),
            limit_price: "100".into(),
            stop_price: String::new(),
            take_profit_price: "110".into(),
            stop_loss_price: "95".into(),
            stop_loss_limit_price: String::new(),
            requested_tif: "day".into(),
        }
    }

    fn reviewed() -> ReviewedOrder {
        review(&bracket_draft(), &instrument_choices()).expect("a valid draft")
    }

    #[test]
    fn a_lone_stop_still_gets_a_recomputed_max_loss() {
        // Security review, 2026-10-08: stop-only and post-fill have no
        // take-profit, so the review used to show no risk at all.
        let mut d = crate::order::ticket::OrderDraft::blank("AAPL.US");
        d.order_type = "limit".into();
        d.limit_price = "100".into();
        d.size = "10".into();
        d.post_fill_stop = true;
        d.stop_loss_price = "95".into();
        let r = review(&d, &instrument_choices()).expect("valid");
        assert!(r.geometry.is_none());
        assert_eq!(r.max_loss, Some(Decimal::from(50)));

        d.post_fill_stop = false;
        d.stop_only = true;
        let r = review(&d, &instrument_choices()).expect("valid");
        assert_eq!(r.max_loss, Some(Decimal::from(50)));

        // A market entry has no price, so no number is invented.
        d.order_type = "market".into();
        let r = review(&d, &instrument_choices()).expect("valid");
        assert_eq!(r.max_loss, None);
    }

    #[test]
    fn reviewing_mints_a_valid_client_order_id() {
        let r = reviewed();
        assert!(
            crate::order::id::is_valid_client_order_id(&r.request.client_order_id),
            "{}",
            r.request.client_order_id
        );
    }

    #[test]
    fn reviewing_the_same_draft_twice_mints_two_different_ids() {
        // THE REMINT RULE (plan settled decision 2). core-api's duplicate
        // branch (submit/http.rs:392-406) echoes the PRIOR order for a reused
        // key WITHOUT comparing request bodies, so a key reused across a
        // changed order returns a 200 describing a different order while the
        // new one is silently never placed. The draft holds no id at all, so
        // every review is a fresh key by construction -- including a review of
        // a draft that happens to be unchanged.
        let a = reviewed();
        let b = reviewed();
        assert_ne!(a.request.client_order_id, b.request.client_order_id);
    }

    #[test]
    fn an_invalid_draft_does_not_review_and_returns_every_issue() {
        let mut draft = bracket_draft();
        draft.size = String::new();
        draft.take_profit_price = "90".into(); // inverted for a long
        let issues = review(&draft, &instrument_choices()).expect_err("must not review");
        assert!(issues.len() >= 2, "{issues:?}");
    }

    #[test]
    fn a_reviewed_order_recomputes_its_geometry_rather_than_echoing_the_form() {
        let r = reviewed();
        let g = r.geometry.expect("bracket geometry");
        assert_eq!(g.risk_per_unit, d("5"));
        assert_eq!(g.reward_per_unit, d("10"));
        assert_eq!(g.risk_reward, Some(d("2")));
        assert!(!g.inverted);
        assert_eq!(r.max_loss, Some(d("50")));
        assert_eq!(r.estimated_notional, Some(d("1000")));
    }

    #[test]
    fn a_market_order_has_no_geometry_rather_than_an_invented_reference_price() {
        // A market order names no price. Inventing one -- a last trade, a
        // quote the browser does not have -- would put a number on the review
        // panel that no rule derived.
        let mut draft = bracket_draft();
        draft.order_type = "market".into();
        draft.limit_price = String::new();
        draft.bracket = false;
        draft.take_profit_price = String::new();
        draft.stop_loss_price = String::new();
        let r = review(&draft, &instrument_choices()).expect("valid");
        assert_eq!(r.geometry, None);
        assert_eq!(r.estimated_notional, None);
        assert_eq!(r.max_loss, None);
    }

    #[test]
    fn a_crypto_bracket_is_refused_at_review_not_at_the_broker() {
        let mut draft = bracket_draft();
        draft.instrument_id = "BTC-USD.X".into();
        draft.size = "0.001".into();
        assert!(review(&draft, &instrument_choices()).is_err());
        draft.bracket = false;
        draft.stop_only = true;
        assert!(
            review(&draft, &instrument_choices()).is_err(),
            "oto is refused for crypto too"
        );
    }

    #[test]
    fn a_stop_only_equity_order_sends_one_oto_leg() {
        let mut draft = bracket_draft();
        draft.bracket = false;
        draft.stop_only = true;
        let r = review(&draft, &instrument_choices()).expect("valid");
        assert_eq!(r.request.order_class, "oto");
        assert!(r.request.take_profit.is_none());
        assert!(r.request.stop_loss.is_some());
        assert_eq!(r.request.protective_stop_px, None);
    }

    #[test]
    fn a_reviewed_crypto_order_carries_and_reports_the_gtc_coercion() {
        // Spec finding I4, end to end through the review snapshot.
        let mut draft = bracket_draft();
        draft.instrument_id = "BTC-USD.X".into();
        draft.size = "0.001".into();
        draft.requested_tif = "day".into();
        // The broker refuses a bracket on crypto (gap #2); a post-fill stop
        // is the protection crypto actually gets.
        draft.bracket = false;
        draft.post_fill_stop = true;
        let r = review(&draft, &instrument_choices()).expect("valid");
        assert_eq!(r.asset_class, AssetClass::Crypto);
        assert_eq!(r.request.order_class, "");
        assert_eq!(
            r.request.protective_stop_px,
            Some(draft.stop_loss_price.trim().to_string())
        );
        assert_eq!(r.tif.effective, "gtc");
        assert_eq!(r.tif.coerced_from.as_deref(), Some("day"));
        assert_eq!(r.request.time_in_force, "gtc");
    }

    #[test]
    fn the_double_submit_guard_lets_exactly_one_click_through() {
        // THE GUARD. Two clicks in one animation frame both see an enabled
        // button, because `disabled:` only takes effect after a re-render.
        // This is a synchronous read-and-set, so the second call observes the
        // first one's write and gets nothing.
        let mut phase = TicketPhase::Reviewing(reviewed());
        let first = begin_submit(&mut phase);
        let second = begin_submit(&mut phase);
        assert!(first.is_some());
        assert!(second.is_none(), "a second click must place nothing");
        assert!(matches!(phase, TicketPhase::Submitting(_)));
    }

    #[test]
    fn the_guard_hands_back_the_snapshot_from_the_phase_not_a_live_draft() {
        let r = reviewed();
        let key = r.request.client_order_id.clone();
        let mut phase = TicketPhase::Reviewing(r);
        let taken = begin_submit(&mut phase).expect("the snapshot");
        assert_eq!(taken.request.client_order_id, key);
    }

    #[test]
    fn nothing_can_be_submitted_from_editing() {
        let mut phase = TicketPhase::Editing;
        assert!(begin_submit(&mut phase).is_none());
        assert!(matches!(phase, TicketPhase::Editing));
    }

    #[test]
    fn a_failed_submission_may_be_retried_with_the_identical_key() {
        // The ONE sanctioned id reuse. A 502 from place_order marks the
        // submission failed but the order MAY have reached Alpaca
        // (submit/http.rs:475-479), so resending the identical key is the only
        // safe retry: core-api's ON CONFLICT dedup turns it into a 200
        // duplicate instead of a second live order.
        let r = reviewed();
        let key = r.request.client_order_id.clone();
        let mut phase = TicketPhase::Settled {
            reviewed: r,
            outcome: SubmitOutcome::Failed {
                code: "bad_gateway".into(),
            },
        };
        let retried = begin_submit(&mut phase).expect("retryable");
        assert_eq!(
            retried.request.client_order_id, key,
            "a retry MUST reuse the key, or the duplicate branch cannot fire"
        );
        assert!(matches!(phase, TicketPhase::Submitting(_)));
    }

    #[test]
    fn a_resumed_submission_is_retryable_with_the_identical_key_and_not_a_success() {
        // IMPORTANT 1 (final whole-branch review). `Resumed` is synthesized
        // when a remount finds a `crate::order::persist` snapshot of an order
        // that was `Submitting` when the previous instance was destroyed; the
        // real response was never observed by this instance, so it must be
        // exactly as same-key-retryable as `Unreachable`/`Failed` and must
        // never read as a success.
        let r = reviewed();
        let key = r.request.client_order_id.clone();
        let mut phase = TicketPhase::Settled {
            reviewed: r,
            outcome: SubmitOutcome::Resumed,
        };
        let retried = begin_submit(&mut phase).expect("retryable");
        assert_eq!(
            retried.request.client_order_id, key,
            "a resumed retry MUST reuse the key, or the duplicate branch cannot fire"
        );
        assert!(matches!(phase, TicketPhase::Submitting(_)));
        assert!(!SubmitOutcome::Resumed.is_success());
    }

    #[test]
    fn a_rejected_or_placed_submission_is_not_retryable() {
        // Retrying a rejection with the same key would hit the duplicate
        // branch and return the OLD rejection, hiding whatever the operator
        // actually just asked for. Retrying a success would be worse.
        for outcome in [
            SubmitOutcome::Rejected {
                client_order_id: Some("capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into()),
                violations: vec![Violation {
                    code: "bad_size".into(),
                    message: "qty must be a positive decimal".into(),
                }],
            },
            SubmitOutcome::Placed {
                client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
                broker_order_id: "b-1".into(),
            },
            SubmitOutcome::Duplicate {
                client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
                prior_status: "submitted".into(),
                broker_order_id: Some("b-1".into()),
            },
            SubmitOutcome::SessionExpired,
            SubmitOutcome::Forbidden,
            SubmitOutcome::Unavailable,
        ] {
            let mut phase = TicketPhase::Settled {
                reviewed: reviewed(),
                outcome: outcome.clone(),
            };
            assert!(
                begin_submit(&mut phase).is_none(),
                "must not be retryable: {outcome:?}"
            );
        }
    }

    #[test]
    fn settling_only_applies_to_a_submission_in_flight() {
        let r = reviewed();
        let key = r.request.client_order_id.clone();
        let mut phase = TicketPhase::Submitting(r);
        let outcome = settle(
            &mut phase,
            &key,
            SubmitOutcome::Placed {
                client_order_id: key.clone(),
                broker_order_id: "b-1".into(),
            },
        );
        assert_eq!(outcome, SettleOutcome::Applied);
        assert!(matches!(phase, TicketPhase::Settled { .. }));

        // A late response arriving after the operator left the phase must not
        // resurrect an outcome panel over a fresh draft.
        let mut editing = TicketPhase::Editing;
        let outcome = settle(&mut editing, &key, SubmitOutcome::Unreachable);
        assert_eq!(outcome, SettleOutcome::Ignored);
        assert!(matches!(editing, TicketPhase::Editing));
    }

    #[test]
    fn settle_with_the_matching_id_applies_the_outcome() {
        // The correct-id case, pinned on its own so a future change cannot
        // make the mismatched-id test above pass by accident (e.g. by
        // dropping the id comparison entirely).
        let r = reviewed();
        let key = r.request.client_order_id.clone();
        let mut phase = TicketPhase::Submitting(r);
        let outcome = settle(
            &mut phase,
            &key,
            SubmitOutcome::Failed {
                code: "bad_gateway".into(),
            },
        );
        assert_eq!(outcome, SettleOutcome::Applied);
        match phase {
            TicketPhase::Settled { reviewed, outcome } => {
                assert_eq!(reviewed.request.client_order_id, key);
                assert_eq!(
                    outcome,
                    SubmitOutcome::Failed {
                        code: "bad_gateway".into()
                    }
                );
            }
            other => panic!("expected Settled, got {other:?}"),
        }
    }

    #[test]
    fn settle_ignores_a_response_for_a_different_order_and_does_not_settle_the_phase() {
        // FINDING 2. Cancel A, submit B; A's late response must not settle
        // B's phase -- that would mislabel B's outcome as A's, and B's own
        // response would then find the phase already `Settled` and no-op, so
        // B's real fate would never be displayed.
        let a = reviewed();
        let b = reviewed();
        assert_ne!(
            a.request.client_order_id, b.request.client_order_id,
            "the remint rule -- otherwise this test proves nothing"
        );
        let b_key = b.request.client_order_id.clone();
        let mut phase = TicketPhase::Submitting(b);

        let outcome = settle(
            &mut phase,
            &a.request.client_order_id,
            SubmitOutcome::Placed {
                client_order_id: a.request.client_order_id.clone(),
                broker_order_id: "b-a".into(),
            },
        );

        assert_eq!(outcome, SettleOutcome::IgnoredMismatchedId);
        match phase {
            TicketPhase::Submitting(r) => {
                assert_eq!(
                    r.request.client_order_id, b_key,
                    "B's submission must still be in flight, untouched by A's response"
                );
            }
            other => panic!("B's phase must still be Submitting, got {other:?}"),
        }
    }

    #[test]
    fn going_back_to_edit_discards_the_reviewed_snapshot_and_its_key() {
        let mut phase = TicketPhase::Reviewing(reviewed());
        let outcome = back_to_edit(&mut phase);
        assert_eq!(outcome, BackToEditOutcome::Discarded);
        assert!(matches!(phase, TicketPhase::Editing));
    }

    #[test]
    fn begin_review_is_refused_while_a_submission_is_in_flight_and_leaves_the_phase_unchanged() {
        // FINDING 1 (final whole-branch review). `on_review` used to be a bare
        // `phase.set(TicketPhase::Reviewing(...))` with no in-flight check --
        // exactly the class of bug `back_to_edit` was built to refuse, reached
        // through a different door: Confirm (-> Submitting), then "Review
        // order" before the re-render disables it.
        let before = TicketPhase::Submitting(reviewed());
        let mut phase = before.clone();

        let outcome = begin_review(&mut phase, reviewed());

        assert_eq!(outcome, ReviewOutcome::RefusedInFlight);
        assert_eq!(
            phase, before,
            "a Submitting phase must be left completely unchanged"
        );
    }

    #[test]
    fn begin_review_applies_from_editing() {
        let mut phase = TicketPhase::Editing;
        let r = reviewed();
        let key = r.request.client_order_id.clone();

        let outcome = begin_review(&mut phase, r);

        assert_eq!(outcome, ReviewOutcome::Applied);
        match phase {
            TicketPhase::Reviewing(r) => assert_eq!(r.request.client_order_id, key),
            other => panic!("expected Reviewing, got {other:?}"),
        }
    }

    #[test]
    fn begin_review_applies_from_settled_a_new_order_after_a_finished_one() {
        // Starting a new order once the last one settled is a normal flow --
        // the ticket's "Start a new order" affordance calls back_to_edit first
        // in this codebase, but begin_review itself must not treat a Settled
        // phase as in-flight, since nothing here is guarding against a NEW
        // review while a DIFFERENT, already-finished order sits settled.
        let mut phase = TicketPhase::Settled {
            reviewed: reviewed(),
            outcome: SubmitOutcome::Placed {
                client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
                broker_order_id: "b-1".into(),
            },
        };
        let r = reviewed();
        let key = r.request.client_order_id.clone();

        let outcome = begin_review(&mut phase, r);

        assert_eq!(outcome, ReviewOutcome::Applied);
        match phase {
            TicketPhase::Reviewing(r) => assert_eq!(r.request.client_order_id, key),
            other => panic!("expected Reviewing, got {other:?}"),
        }
    }

    #[test]
    fn the_full_guarded_sequence_only_settles_when_the_id_matches() {
        // MINOR 4 (final whole-branch review). begin_submit's returned id
        // being the one handed to settle is the entire late-response defense;
        // each function is tested alone above but never composed. A refactor
        // that re-read the id from the phase or the draft instead of using
        // begin_submit's return value would break nothing red without this.
        let r = review(&bracket_draft(), &instrument_choices()).expect("a valid draft");
        let mut phase = TicketPhase::Editing;
        assert_eq!(begin_review(&mut phase, r), ReviewOutcome::Applied);

        let started = begin_submit(&mut phase).expect("reviewing -> submitting");
        let correct_id = started.request.client_order_id.clone();

        let outcome = settle(
            &mut phase,
            &correct_id,
            SubmitOutcome::Placed {
                client_order_id: correct_id.clone(),
                broker_order_id: "b-1".into(),
            },
        );
        assert_eq!(outcome, SettleOutcome::Applied);
        assert!(matches!(phase, TicketPhase::Settled { .. }));

        // Same sequence, but settle is called with a DIFFERENT id than the one
        // begin_submit actually returned.
        let r2 = review(&bracket_draft(), &instrument_choices()).expect("a valid draft");
        let mut phase2 = TicketPhase::Editing;
        assert_eq!(begin_review(&mut phase2, r2), ReviewOutcome::Applied);
        let started2 = begin_submit(&mut phase2).expect("reviewing -> submitting");
        let wrong_id = format!("{}-not-it", started2.request.client_order_id);

        let outcome2 = settle(
            &mut phase2,
            &wrong_id,
            SubmitOutcome::Placed {
                client_order_id: wrong_id.clone(),
                broker_order_id: "b-2".into(),
            },
        );
        assert_eq!(outcome2, SettleOutcome::IgnoredMismatchedId);
        assert!(
            matches!(phase2, TicketPhase::Submitting(_)),
            "settling with the wrong id must not settle the phase"
        );
    }

    /// #81. After an `Unreachable`/`Failed`/`Resumed` outcome the order may
    /// have reached the broker. "Back to edit" (and "Start a new order", which
    /// goes through the same function) used to discard the snapshot and its
    /// key, so reviewing again minted a FRESH key and a second live order went
    /// out if the first had landed. While the fate is unknown the only move is
    /// a retry with the same key, which core-api always resolves (#78, #82).
    #[test]
    fn back_to_edit_refuses_while_an_orders_fate_is_unknown() {
        for outcome in [
            SubmitOutcome::Unreachable,
            SubmitOutcome::Resumed,
            SubmitOutcome::Failed {
                code: "bad_gateway".into(),
            },
        ] {
            let before = TicketPhase::Settled {
                reviewed: reviewed(),
                outcome: outcome.clone(),
            };
            let mut phase = before.clone();
            assert_eq!(
                back_to_edit(&mut phase),
                BackToEditOutcome::RefusedUnknownFate,
                "{outcome:?}"
            );
            assert_eq!(phase, before, "{outcome:?}: the key must survive");
            assert!(fate_unknown(&phase), "{outcome:?}");
        }
    }

    /// A KNOWN outcome -- placed, or refused before anything was placed -- may
    /// be left; the next review's fresh key is correct there.
    #[test]
    fn back_to_edit_allows_leaving_a_known_outcome() {
        for outcome in [
            SubmitOutcome::Rejected {
                client_order_id: None,
                violations: vec![],
            },
            SubmitOutcome::Placed {
                client_order_id: "capy-1".into(),
                broker_order_id: "b-1".into(),
            },
            SubmitOutcome::SessionExpired,
        ] {
            let mut phase = TicketPhase::Settled {
                reviewed: reviewed(),
                outcome: outcome.clone(),
            };
            assert!(!fate_unknown(&phase), "{outcome:?}");
            assert_eq!(
                back_to_edit(&mut phase),
                BackToEditOutcome::Discarded,
                "{outcome:?}"
            );
            assert_eq!(phase, TicketPhase::Editing);
        }
    }

    /// The persisted in-flight key is dropped only once the fate is known, so
    /// a reload after `Unreachable` resumes into a same-key retry.
    #[test]
    fn the_in_flight_key_is_kept_until_the_fate_is_known() {
        assert!(!clears_in_flight(&SubmitOutcome::Unreachable));
        assert!(!clears_in_flight(&SubmitOutcome::Failed {
            code: "bad_gateway".into()
        }));
        assert!(clears_in_flight(&SubmitOutcome::Placed {
            client_order_id: "capy-1".into(),
            broker_order_id: "b-1".into(),
        }));
        assert!(clears_in_flight(&SubmitOutcome::Rejected {
            client_order_id: None,
            violations: vec![],
        }));
    }

    #[test]
    fn back_to_edit_refuses_to_abandon_an_in_flight_submission() {
        // FINDING 1. Without this refusal: operator submits A, hits back
        // while A is in flight, edits, reviews (minting a NEW key B), and
        // submits -- two live orders with different keys.
        let before = TicketPhase::Submitting(reviewed());
        let mut phase = before.clone();

        let outcome = back_to_edit(&mut phase);

        assert_eq!(outcome, BackToEditOutcome::RefusedInFlight);
        assert_eq!(
            phase, before,
            "a Submitting phase must be left completely unchanged"
        );
    }

    #[test]
    fn a_202_is_placed() {
        let o = classify_place_response(
            202,
            r#"{"client_order_id":"capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427","broker_order_id":"b-1","status":"submitted"}"#,
            SENT,
        );
        assert_eq!(
            o,
            SubmitOutcome::Placed {
                client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
                broker_order_id: "b-1".into(),
            }
        );
        assert!(o.is_success());
    }

    #[test]
    fn a_200_duplicate_is_success_not_an_error() {
        // core-api returns 200 {"duplicate": true} when the write-ahead
        // ON CONFLICT fires -- i.e. this exact request was already submitted
        // and NO second order was placed. That is the idempotency key working
        // as designed. Every consumer treats it as success.
        let o = classify_place_response(
            200,
            r#"{"client_order_id":"capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427","status":"submitted","broker_order_id":"b-1","duplicate":true}"#,
            SENT,
        );
        assert_eq!(
            o,
            SubmitOutcome::Duplicate {
                client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
                prior_status: "submitted".into(),
                broker_order_id: Some("b-1".into()),
            }
        );
        assert!(o.is_success());
    }

    /// #82. A same-key retry after a 502 used to come back as a duplicate of
    /// the FAILED attempt and render green -- "Already submitted, no second
    /// order was placed" -- while nothing rested at the broker. It is an
    /// unknown-fate failure, and a same-key retry is exactly the right move.
    #[test]
    fn a_duplicate_of_a_failed_or_pending_attempt_is_not_a_success() {
        for prior in ["failed", "pending"] {
            let body = format!(
                r#"{{"client_order_id":"capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427","status":"{prior}","broker_order_id":null,"duplicate":true}}"#
            );
            let o = classify_place_response(200, &body, SENT);
            assert!(!o.is_success(), "{prior}: {o:?}");
            assert!(o.is_same_id_retryable(), "{prior}: {o:?}");
        }
    }

    /// A duplicate of a risk-REJECTED attempt placed nothing and a replay only
    /// echoes the rejection: a refusal, not a success, and not retryable.
    #[test]
    fn a_duplicate_of_a_rejected_attempt_is_a_refusal() {
        let o = classify_place_response(
            200,
            r#"{"client_order_id":"capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427","status":"rejected","broker_order_id":null,"duplicate":true}"#,
            SENT,
        );
        assert!(!o.is_success(), "{o:?}");
        assert!(!o.is_same_id_retryable(), "{o:?}");
    }

    #[test]
    fn a_422_carries_every_violation_never_just_the_first() {
        // risk/validate.rs::evaluate is not fail-fast; submit_order echoes the
        // FULL array (http.rs:451-453) and
        // multiple_violations_are_all_reported pins a 3-violation reject.
        let o = classify_place_response(
            422,
            r#"{"client_order_id":"capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427","status":"rejected","violations":[
                {"code":"bad_size","message":"qty must be a positive decimal"},
                {"code":"missing_price","message":"limit order requires limit_price"},
                {"code":"bad_bracket_leg","message":"bracket requires stop_loss.stop_price"}]}"#,
            SENT,
        );
        match o {
            SubmitOutcome::Rejected {
                client_order_id,
                violations,
            } => {
                assert_eq!(
                    client_order_id.as_deref(),
                    Some("capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427")
                );
                assert_eq!(violations.len(), 3);
                assert_eq!(violations[0].code, "bad_size");
                assert_eq!(
                    violations[2].message,
                    "bracket requires stop_loss.stop_price"
                );
            }
            other => panic!("expected Rejected, got {other:?}"),
        }
    }

    #[test]
    fn a_malformed_client_order_id_is_its_own_outcome_not_a_risk_rejection() {
        // submit/http.rs:315-326 is a SEPARATE branch, before write-ahead
        // runs, with client_order_id null and the literal code
        // bad_client_order_id (which is not a ViolationCode variant). It means
        // this client's own minting is broken -- a bug to escalate, not an
        // order to fix.
        let o = classify_place_response(
            422,
            r#"{"client_order_id":null,"status":"rejected","violations":[{"code":"bad_client_order_id","message":"client_order_id must start with `capy-`"}]}"#,
            SENT,
        );
        assert_eq!(
            o,
            SubmitOutcome::BadClientOrderId {
                message: "client_order_id must start with `capy-`".into()
            }
        );
        assert!(!o.is_success());
        assert!(!o.is_same_id_retryable());
    }

    #[test]
    fn transport_and_auth_failures_map_to_distinct_outcomes() {
        assert_eq!(
            classify_place_response(401, "", SENT),
            SubmitOutcome::SessionExpired
        );
        assert_eq!(
            classify_place_response(403, "", SENT),
            SubmitOutcome::Forbidden
        );
        assert_eq!(
            classify_place_response(404, "", SENT),
            SubmitOutcome::Unavailable
        );
        assert_eq!(
            classify_place_response(409, r#"{"error":"nothing closeable"}"#, SENT),
            SubmitOutcome::Refused {
                code: "conflict".into()
            }
        );
        assert_eq!(
            classify_place_response(400, r#"{"error":"map: no alpaca venue"}"#, SENT),
            SubmitOutcome::Refused {
                code: "bad_request".into()
            }
        );
    }

    #[test]
    fn a_5xx_is_failed_and_retryable_with_the_same_key() {
        // A 502 marks the submission failed server-side but the order MAY
        // have reached Alpaca. Same-key retry is the only safe response.
        let o = classify_place_response(502, r#"{"error":"place_order: timeout"}"#, SENT);
        assert_eq!(
            o,
            SubmitOutcome::Failed {
                code: "bad_gateway".into()
            }
        );
        assert!(o.is_same_id_retryable());
        assert!(classify_place_response(500, "", SENT).is_same_id_retryable());
    }

    #[test]
    fn an_unknown_status_is_fate_unknown_and_same_key_retryable_not_a_forced_remint() {
        // MINOR 3. An unknown status is not proof the order never reached the
        // broker -- an ingress or proxy in front of core-api can itself emit
        // a 408 or 429 AFTER core-api already accepted the order. Forcing a
        // remint (Refused) in that case would place a second live order on
        // retry. `Failed` is the same fate-unknown/same-key-retryable posture
        // already used for `unexpected_200`.
        for status in [408, 429, 600, 100] {
            let o = classify_place_response(status, "", SENT);
            assert_eq!(
                o,
                SubmitOutcome::Failed {
                    code: "unexpected_status".into()
                },
                "status {status}"
            );
            assert!(o.is_same_id_retryable(), "status {status}");
            assert!(!o.is_success(), "status {status}");
        }
    }

    #[test]
    fn no_internal_error_detail_ever_reaches_the_outcome() {
        // The generic core-api envelope embeds internal state: "map:
        // {MapError}", "write_ahead: ...", "place_order: ...". Those can name
        // hosts, symbols, and driver errors. Only a fixed code crosses.
        for (status, body) in [
            (
                400,
                r#"{"error":"map: unknown venue for CORE-API-INTERNAL"}"#,
            ),
            (
                500,
                r#"{"error":"write_ahead: pool timed out at 10.0.0.5:5432"}"#,
            ),
            (
                502,
                r#"{"error":"place_order: https://paper-api.example/v2/orders 429"}"#,
            ),
        ] {
            let rendered = format!("{:?}", classify_place_response(status, body, SENT));
            assert!(!rendered.contains("CORE-API-INTERNAL"), "{rendered}");
            assert!(!rendered.contains("10.0.0.5"), "{rendered}");
            assert!(!rendered.contains("paper-api.example"), "{rendered}");
        }
    }

    #[test]
    fn an_unreadable_body_never_downgrades_an_acceptance_to_a_failure() {
        // A 202 IS an acceptance whether or not we could parse the ids out of
        // it. Reporting it as a failure would invite a retry the operator does
        // not need -- harmless with the idempotency key, but a lie on screen.
        let o = classify_place_response(202, "not json at all", SENT);
        assert!(matches!(o, SubmitOutcome::Placed { .. }));
        assert!(o.is_success());
    }

    #[test]
    fn a_202_with_no_client_order_id_in_the_body_falls_back_to_the_sent_key() {
        // MINOR 5. The client minted this key and sent it; the server never
        // invents one, so on a genuine 202 the sent key IS correct. Surfacing
        // an empty string instead would give the operator an outcome they
        // cannot reconcile against anything.
        let o = classify_place_response(202, "not json at all", SENT);
        assert_eq!(
            o,
            SubmitOutcome::Placed {
                client_order_id: SENT.into(),
                broker_order_id: String::new(),
            }
        );

        // Also exercised with well-formed JSON that simply omits the key.
        let o = classify_place_response(202, r#"{"broker_order_id":"b-1"}"#, SENT);
        assert_eq!(
            o,
            SubmitOutcome::Placed {
                client_order_id: SENT.into(),
                broker_order_id: "b-1".into(),
            }
        );
    }

    #[test]
    fn an_unparseable_422_still_reports_a_rejection_rather_than_nothing() {
        let o = classify_place_response(422, "not json at all", SENT);
        match o {
            SubmitOutcome::Rejected { violations, .. } => assert_eq!(violations.len(), 1),
            other => panic!("expected Rejected, got {other:?}"),
        }
    }
}
