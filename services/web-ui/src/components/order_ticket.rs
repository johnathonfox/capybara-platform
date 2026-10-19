//! The order ticket: the first surface in this app that can move money.
//!
//! It owns the **draft** and nothing else. The phase, the idempotency key, the
//! double-submit guard and the network call all live outside it —
//! [`crate::order::state`] and [`crate::screens::trading`] — so the guard has
//! one home and the reviewed snapshot can never be substituted from a live
//! form. `ReadSignal<TicketPhase>` comes down; `EventHandler`s go up. No
//! writable `Signal` is ever handed to a child.
//!
//! # Structural safety rules
//!
//! - **There is no `<form>` element here.** A form gives the browser a native
//!   submit path, and Dioxus 0.7.9 does not intercept submits — the rsx
//!   `prevent_default` attribute is a deprecated no-op
//!   (`dioxus-html-0.7.9/src/attribute_groups.rs:219-221`). That was a live
//!   password-in-the-URL bug on the login screen (spec finding L1). Removing
//!   the element removes the class of bug rather than defending against it.
//! - **Every button is `r#type: "button"` with an explicit `onclick`.** A
//!   `type="submit"` confirm would let Enter-Enter place a live order from a
//!   text field.
//! - **Inputs disable the moment the order is under review** ([`inputs_disabled`]),
//!   so the operator cannot edit behind a review panel and confirm something
//!   they never saw.
//! - **The confirm affordance is an inline expanding panel, never an overlay
//!   modal.** Dioxus 0.7.9 ships no focus trap, and native `<dialog>` only gets
//!   modal semantics from a JS `showModal()` call.
//! - **`violation.message` is a text node.** No `dangerous_inner_html` on this
//!   screen. Rejection panels never auto-dismiss.
//! - **`disabled:` on the confirm button is display, not the guard.** It only
//!   takes effect after a re-render, so two clicks in one animation frame both
//!   see it enabled. [`crate::order::state::begin_submit`] is the correctness
//!   mechanism, and it lives one level up in [`crate::screens::trading`] — this
//!   component never touches the phase, only requests transitions via
//!   `on_confirm: EventHandler<()>`, which deliberately carries no payload so
//!   there is nothing here for a caller to substitute the snapshot with.
//!
//! # Money
//!
//! Every price and quantity in the review panel renders the request's own
//! string verbatim. The `Decimal` values from [`crate::order::geometry`] are
//! shown beside them as *recomputed* figures and never written back into the
//! request (CLAUDE.md principle #4).

use contracts::registry::AssetClass;
use dioxus::prelude::*;
use rust_decimal::Decimal;

use crate::order::geometry::{risk_reward_unavailable_reason, RecomputedGeometry};
use crate::order::state::{fate_unknown, ReviewedOrder, SubmitOutcome, TicketPhase, Violation};
use crate::order::ticket::{
    auction_hint, instrument_choices, tif_label, validate_draft, DerivedTif, InstrumentChoice,
    OrderDraft, SizeMode, ORDER_TYPES, SIDES, TIME_IN_FORCES,
};

/// The note that makes a silent server-side coercion visible (spec finding I4).
///
/// `submit/order.rs:33-38` rewrites `time_in_force` to `"gtc"` for any crypto
/// instrument on the way to Alpaca, and stores the *pre-mapping* value in
/// `order_submissions.request`, so without this note the coercion is invisible
/// on screen *and* in the audit trail. Reviewing "BTC-USD.X market DAY" and
/// then having a GTC order rest overnight is the *never trust stated numbers*
/// failure the legacy system taught.
pub fn tif_note(tif: &DerivedTif) -> Option<String> {
    let requested = tif.coerced_from.as_deref()?;
    Some(format!(
        "Time in force will be sent as {}, not {}. Crypto orders are always \
         GTC at the broker — core-api coerces them regardless of what is asked \
         for, so a DAY crypto order would rest overnight.",
        tif.effective, requested
    ))
}

/// The warning for legs on the wrong sides for this direction. Mirrors the
/// server's own `BadBracketLeg` geometry check, which will reject the order —
/// showing it here saves a round trip and, more importantly, explains it.
pub fn geometry_warning(g: &RecomputedGeometry) -> Option<&'static str> {
    if g.inverted {
        Some(
            "Bracket geometry is inverted for this side: a buy needs its \
             take-profit ABOVE its stop-loss, a sell needs it BELOW. core-api \
             will reject this.",
        )
    } else {
        None
    }
}

/// The warning for an entry priced outside its own bracket legs (review
/// finding 2, final whole-branch review). `RecomputedGeometry::inverted` only
/// compares the take-profit and stop-loss legs against EACH OTHER; an entry
/// that itself sits beyond one of them slips straight through that check
/// (`inverted` stays `false`) while risk or reward per unit goes zero or
/// negative. This is a SEPARATE fact from `inverted` and is rendered as a
/// separate, prominent warning — never collapsed into it, and never left for
/// the R:R fallback line alone to (mis)explain.
pub fn entry_outside_bracket_warning(g: &RecomputedGeometry) -> Option<String> {
    if !g.entry_outside_bracket {
        return None;
    }
    Some(format!(
        "Entry is priced outside its own bracket: {}. Risk/reward could not be \
         computed, and a negative number in the risk/reward figures below is a \
         LOSS, never a gain, however the sign reads.",
        risk_reward_unavailable_reason(g)
    ))
}

/// The "worst case at the stop" line. A negative `max_loss` — reachable
/// whenever [`RecomputedGeometry::entry_outside_bracket`] is true — must not
/// be able to read as a gain just because the sign flipped (review finding 2:
/// "risk/unit 105 · reward/unit -90" and "worst case at the stop -50" with no
/// warning anywhere is a negative loss that reads as a gain). The raw signed
/// decimal is never hidden or `.abs()`-ed away — that would hide real
/// information about direction — but a negative value gets an explicit,
/// unambiguous label alongside it.
pub fn max_loss_line(loss: Decimal) -> String {
    if loss < Decimal::ZERO {
        format!("worst case at the stop {loss} — a LOSS, never a gain, however the sign reads")
    } else {
        format!("worst case at the stop {loss}")
    }
}

/// Whether "Start a new order" must present a blank draft rather than the
/// just-placed one (Minor 4, final whole-branch review). Only for a
/// genuinely SUCCESSFUL settlement: confirming an unchanged draft again after
/// a `Placed`/`Duplicate` would place a second, distinct live order under a
/// fresh key with no idempotency protection (the key differs, so core-api's
/// dedup cannot fire). A non-success settlement (rejected, forbidden,
/// session-expired, ...) placed **nothing**, so leaving the draft populated
/// there is not the same hazard, and lets the operator fix one field and
/// resubmit without retyping the whole order.
pub fn should_clear_draft_on_dismiss(phase: &TicketPhase) -> bool {
    matches!(phase, TicketPhase::Settled { outcome, .. } if outcome.is_success())
}

/// Whether the draft inputs are frozen. True for every phase but `Editing`.
pub fn inputs_disabled(phase: &TicketPhase) -> bool {
    !matches!(phase, TicketPhase::Editing)
}

/// Whether the confirm button renders disabled. **Display only** — see the
/// module doc; `order::state::begin_submit` is the guard.
pub fn confirm_disabled(phase: &TicketPhase) -> bool {
    match phase {
        TicketPhase::Reviewing(_) => false,
        TicketPhase::Settled { outcome, .. } => !outcome.is_same_id_retryable(),
        _ => true,
    }
}

/// The confirm button's label. A retry after an ambiguous failure says so
/// *and* says the same id is reused — otherwise an operator has no way to know
/// why retrying after a 502 is safe.
pub fn confirm_label(phase: &TicketPhase) -> &'static str {
    match phase {
        TicketPhase::Submitting(_) => "Placing…",
        TicketPhase::Settled { outcome, .. } if outcome.is_same_id_retryable() => {
            "Retry with the same order id"
        }
        _ => "Place order",
    }
}

/// Headline and container classes for an outcome.
///
/// Two rules encoded here. A **duplicate is styled as a success**: it means the
/// idempotency key fired and no second order was placed. And an **ambiguous
/// failure says "may"**: `submit_order` returns 502 on any `place_order` error
/// including a timeout where the order did reach Alpaca, so "failed" on its own
/// would be a lie an operator acts on.
pub fn outcome_headline(outcome: &SubmitOutcome) -> (&'static str, &'static str) {
    const OK: &str = "bg-emerald-50 text-emerald-900";
    const BAD: &str = "bg-red-50 text-red-900";
    const WARN: &str = "bg-amber-50 text-amber-900";
    match outcome {
        SubmitOutcome::Placed { .. } => ("Order placed.", OK),
        SubmitOutcome::Duplicate { .. } => ("Already submitted — no second order was placed.", OK),
        SubmitOutcome::Rejected { .. } => ("Rejected by the risk engine.", BAD),
        SubmitOutcome::BadClientOrderId { .. } => (
            "This browser produced a malformed order id. Do not place orders \
             from this page until it is fixed.",
            BAD,
        ),
        SubmitOutcome::SessionExpired => ("Session expired. Sign in again.", WARN),
        SubmitOutcome::Forbidden => (
            "Refused. The session could not be verified for a mutating request.",
            BAD,
        ),
        SubmitOutcome::Unavailable => (
            "Trading is disarmed on this deployment; no order was placed.",
            WARN,
        ),
        SubmitOutcome::Refused { .. } => ("Refused by the server; no order was placed.", BAD),
        SubmitOutcome::Failed { .. } => (
            "Submission failed. The order MAY still have reached the broker — \
             check the blotter below before retrying.",
            WARN,
        ),
        SubmitOutcome::Unreachable => (
            "Could not reach the server. The order MAY have been placed — \
             check the blotter below before retrying.",
            WARN,
        ),
        SubmitOutcome::Resumed => (
            "Resumed after a reload. This order was being placed when this page \
             was last open — it MAY have been placed — check the blotter below, \
             or retry with the same order id.",
            WARN,
        ),
    }
}

/// A short, non-identifying detail line, or `None`. Carries a **code**, never
/// core-api's internal error text — that envelope embeds hosts, DSN fragments
/// and vendor URLs. The one exception is a duplicate's `prior_status`, which is
/// a plain status word the operator must see: "already submitted" and "already
/// submitted, prior status rejected" are very different facts.
pub fn outcome_detail(outcome: &SubmitOutcome) -> Option<String> {
    match outcome {
        SubmitOutcome::Refused { code } | SubmitOutcome::Failed { code } => Some(code.clone()),
        SubmitOutcome::Duplicate { prior_status, .. } => Some(prior_status.clone()),
        _ => None,
    }
}

/// The line shown when no CSRF token is available.
///
/// Deliberately does **not** say submission is disabled, because it is not —
/// see `api::csrf_header_value` and the plan's settled decision 5. With
/// `AUTH_ENABLED=false` there is no token to have, and core-api requires none.
/// A `None` token can also mean "still loading" (the SSR future has not
/// resolved yet), which is why the caller must never hard-disable the confirm
/// control on this warning alone — see [`crate::csrf::use_csrf_token`]'s doc.
pub fn csrf_warning(csrf_available: bool) -> Option<&'static str> {
    if csrf_available {
        None
    } else {
        Some(
            "No CSRF token is available for this page. If this deployment \
             requires one, the server will refuse the order and say so; it is \
             expected when authentication is turned off.",
        )
    }
}

/// A stable key for a violation row. Violations have no id and never reorder,
/// but keying on an index is banned outright on this screen, and two
/// violations can legitimately share a code (two `missing_price` on one
/// stop-limit), so the key is code + message.
pub fn violation_key(v: &Violation) -> String {
    format!("{}:{}", v.code, v.message)
}

/// The order ticket.
///
/// `phase` comes down read-only; every transition is requested upward. The
/// parent is `crate::screens::trading`, which owns the phase signal, runs the
/// synchronous double-submit guard in `on_confirm`, and makes the network call.
/// `on_confirm` deliberately carries **no payload**: the request that is sent
/// is the snapshot stored in the phase, never anything re-read from this
/// component's live draft.
/// The protection an order carries at the broker (gap #2). One choice, so
/// the draft's three flags can never disagree.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Protection {
    None,
    Bracket,
    StopOnly,
    PostFill,
}

impl Protection {
    pub const ALL: [Protection; 4] = [
        Protection::None,
        Protection::Bracket,
        Protection::StopOnly,
        Protection::PostFill,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Protection::None => "None",
            Protection::Bracket => "Bracket",
            Protection::StopOnly => "Stop only",
            Protection::PostFill => "Post-fill stop",
        }
    }

    /// Whether the broker must accept an advanced order class (bracket/oto),
    /// which it refuses for crypto and out of hours.
    pub fn needs_legs(self) -> bool {
        matches!(self, Protection::Bracket | Protection::StopOnly)
    }

    /// Set the draft's flags for this choice, clearing the others.
    pub fn apply(self, d: &mut OrderDraft) {
        d.bracket = self == Protection::Bracket;
        d.stop_only = self == Protection::StopOnly;
        d.post_fill_stop = self == Protection::PostFill;
    }
}

/// Read the selector's state back off a draft.
pub fn protection_of(d: &OrderDraft) -> Protection {
    if d.bracket {
        Protection::Bracket
    } else if d.stop_only {
        Protection::StopOnly
    } else if d.post_fill_stop {
        Protection::PostFill
    } else {
        Protection::None
    }
}

/// Whether extended hours can apply to this draft: a limit order on a stock.
/// Alpaca's rule, not ours: it rejects `extended_hours` on anything but a
/// limit order, and crypto has no session to extend.
pub fn extended_hours_applies(d: &OrderDraft, choices: &[InstrumentChoice]) -> bool {
    d.order_type == "limit"
        && crate::order::ticket::resolve_choice(choices, &d.instrument_id)
            .is_some_and(|c| c.asset_class != AssetClass::Crypto)
}

/// Whether the broker takes no attached legs (a bracket, a stop-only OTO) on
/// this draft: crypto, extended hours, an auction, or a fractional or dollar
/// size. Extended hours counts only where it can apply, so a box left ticked
/// from an earlier limit order does not refuse legs on the market order now
/// on the ticket.
pub fn legs_refused(d: &OrderDraft, choices: &[InstrumentChoice]) -> bool {
    let crypto = crate::order::ticket::resolve_choice(choices, &d.instrument_id)
        .is_some_and(|c| c.asset_class == AssetClass::Crypto);
    crypto
        || (d.extended_hours && extended_hours_applies(d, choices))
        || matches!(d.requested_tif.trim(), "opg" | "cls")
        || d.size_mode == SizeMode::Notional
        || crate::order::ticket::is_fractional(d.size.trim())
}

/// What the account holds in the ticket's instrument, as far as the ticket
/// knows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Held {
    Flat,
    Long,
    Short,
    /// The positions could not be read.
    Unknown,
}

/// What `held` (instrument id, long) says about `instrument_id`. `None` is
/// positions not read (yet, or at all).
pub fn held_in(held: Option<&[(String, bool)]>, instrument_id: &str) -> Held {
    match held {
        None => Held::Unknown,
        Some(rows) => match rows.iter().find(|(id, _)| id == instrument_id) {
            None => Held::Flat,
            Some((_, true)) => Held::Long,
            Some((_, false)) => Held::Short,
        },
    }
}

/// The ticket's `held` from the broker's positions: (instrument id, long).
/// A position is short when the broker says so or its quantity is negative;
/// a zero quantity holds nothing.
pub fn held_from(rows: &[crate::api::PositionView]) -> Vec<(String, bool)> {
    rows.iter()
        .filter_map(|r| {
            let qty = crate::order::geometry::parse_money(r.qty.trim())?;
            if qty.is_zero() {
                return None;
            }
            let short = r.side.as_deref() == Some("short") || qty.is_sign_negative();
            Some((r.instrument_id.clone(), !short))
        })
        .collect()
}

/// The protection a ticket starts with, and follows until the operator picks
/// one (operator request 2026-10-19: "a bracket order by default"): a bracket
/// wherever the order can carry one, and none where the broker takes no legs.
/// None too where the order would trade against what the account holds: a
/// sell from a long (or one the ticket cannot rule out) trims it, and a buy
/// against a short covers it, and either bracket's legs would trade back into
/// the position the order is leaving.
pub fn default_protection(legs_refused: bool, side: &str, held: Held) -> Protection {
    if legs_refused {
        return Protection::None;
    }
    match (side, held) {
        ("sell", Held::Long | Held::Unknown) | ("buy", Held::Short) => Protection::None,
        _ => Protection::Bracket,
    }
}

/// A new ticket's draft: blank, with the default protection already on it, so
/// the page as served and as hydrated both show it (holdings unknown yet).
pub fn fresh_draft(instrument_id: &str, choices: &[InstrumentChoice]) -> OrderDraft {
    let mut d = OrderDraft::blank(instrument_id);
    default_protection(legs_refused(&d, choices), &d.side, Held::Unknown).apply(&mut d);
    d
}

/// Why this protection is unavailable on the current ticket, or `None`.
/// Drives the selector's disabled state and its tooltip; `validate_draft`
/// refuses the same combinations, so a choice made before the ticket changed
/// is still caught at review.
pub fn protection_refusal(
    p: Protection,
    legs_refused: bool,
    sell: bool,
    crypto: bool,
) -> Option<&'static str> {
    match p {
        Protection::Bracket | Protection::StopOnly if legs_refused => {
            Some("The broker refuses this for crypto, a fractional or dollar size, out of hours and at the open or close")
        }
        Protection::PostFill if sell && crypto => {
            Some("On a crypto sell, core-api would buy back what you sold: crypto cannot be short")
        }
        _ => None,
    }
}

/// One sentence on what the chosen protection does.
pub fn protection_hint(
    p: Protection,
    legs_refused: bool,
    sell: bool,
    crypto: bool,
) -> &'static str {
    match p {
        Protection::None if legs_refused && sell && crypto => {
            "No broker-held exit. The broker takes no attached stop on a crypto sell, and a post-fill stop would buy back what you sold."
        }
        Protection::None if legs_refused && sell => {
            "No broker-held exit. The broker takes no attached legs on this order (a fractional or dollar size, extended hours or an auction); a post-fill stop protects it if this sell opens a short."
        }
        Protection::None if legs_refused => {
            "No broker-held exit. The broker takes no attached legs on this order (crypto, a fractional or dollar size, extended hours or an auction); a post-fill stop is the protection it still accepts."
        }
        Protection::None => "No broker-held exit. The position will show as unprotected.",
        Protection::Bracket => "Take-profit and stop-loss legs held at Alpaca with the entry.",
        Protection::StopOnly => "A single stop-loss leg held at Alpaca with the entry (OTO).",
        Protection::PostFill if crypto => {
            "core-api places a broker-held stop as soon as the entry fills."
        }
        Protection::PostFill if sell => {
            "core-api places a buy-to-close stop once the sell fills: it protects a short. If this sell only trims a long, the broker refuses that stop. It triggers in regular hours only."
        }
        // core-api places an equity post-fill stop as a plain stop, which
        // elects on regular-session prints only (`protect/plan.rs`).
        Protection::PostFill => {
            "core-api places a broker-held stop as soon as the entry fills. A stock's stop triggers in regular hours only: pre-market and after-hours moves are not covered."
        }
    }
}

/// The fields whose errors render under their own input. Anything else stays
/// in the list below the form.
const INLINE_FIELDS: &[&str] = &[
    "instrument_id",
    "size",
    "limit_price",
    "stop_price",
    "take_profit_price",
    "stop_loss_price",
    "stop_loss_limit_price",
    "protection",
    "bracket",
];

/// The first issue for `field`, if any.
pub fn field_issue(issues: &[crate::order::ticket::DraftIssue], field: &str) -> Option<String> {
    issues
        .iter()
        .find(|i| i.field == field)
        .map(|i| i.message.clone())
}

/// Classes for one half of the Buy / Sell control. The selected side wears
/// its own colour; a sell never looks like a buy.
pub fn side_tab_class(side: &str, selected: bool) -> &'static str {
    match (side, selected) {
        ("sell", true) => "min-h-10 rounded-md bg-sell text-sm font-semibold text-on-fill disabled:opacity-60",
        (_, true) => "min-h-10 rounded-md bg-buy text-sm font-semibold text-on-fill disabled:opacity-60",
        _ => "min-h-10 rounded-md text-sm font-semibold text-slate-600 hover:text-slate-900 disabled:opacity-60",
    }
}

/// The confirm button's words: the order restated, plus the mode, so the last
/// click before money moves says what it does (UI review P0).
pub fn submit_label(
    phase: &TicketPhase,
    r: &crate::order::request::OrderRequest,
    mode_word: &str,
) -> String {
    let base = confirm_label(phase);
    if base != "Place order" {
        return base.to_string();
    }
    let size = match (r.qty.as_deref(), r.notional.as_deref()) {
        (Some(q), _) => q.to_string(),
        (None, Some(n)) => format!("${n} of"),
        (None, None) => String::new(),
    };
    format!(
        "Place {} {} {} · {}",
        r.side, size, r.instrument_id, mode_word
    )
    .split_whitespace()
    .collect::<Vec<_>>()
    .join(" ")
}

#[component]
pub fn OrderTicket(
    phase: ReadSignal<TicketPhase>,
    csrf_available: bool,
    on_review: EventHandler<OrderDraft>,
    on_back_to_edit: EventHandler<()>,
    on_confirm: EventHandler<()>,
    on_dismiss: EventHandler<()>,
    /// B9: a draft to load (a trade idea's levels), tagged with a counter so
    /// the same idea can be loaded again after an edit. Applied only while
    /// editing, never over a review or a submission in flight.
    #[props(default)]
    seed: Option<(u64, OrderDraft)>,
    /// What the account holds, as (instrument id, long), for the default
    /// protection ([`default_protection`]). `None` while positions are not
    /// read.
    #[props(default)]
    held: Option<Vec<(String, bool)>>,
) -> Element {
    // Parsed once from the registry embedded in `crates/contracts`; no I/O,
    // but still a full serde_yaml parse -- use_hook memoizes it for the life
    // of this component so it does not re-run on every keystroke's re-render.
    let choices = use_hook(instrument_choices);
    let first = choices
        .first()
        .map(|c| c.id.clone())
        .unwrap_or_else(|| "AAPL.US".to_string());
    let first_for_draft = first.clone();
    let choices_for_draft = choices.clone();
    let mut draft = use_signal(move || fresh_draft(&first_for_draft, &choices_for_draft));
    // What the instrument box shows while the operator is typing in it
    // (operator request, 2026-10-09: no `.US` to type). `None`: it shows the
    // draft's canonical id. The draft itself holds the resolved id on every
    // keystroke (`draft_instrument_id`), so validation, the quote and the
    // request never see the raw text.
    let mut instrument_text = use_signal(|| None::<String>);
    let mut applied_seed = use_signal(|| 0u64);
    let mut levels_answer = use_signal(|| {
        None::<(
            crate::order::levels::LevelsAsk,
            Result<crate::api::LevelsView, String>,
        )>
    });
    let mut levels_pending = use_signal(|| false);
    // The take-profit and stop-loss the ticket last filled in itself, so it
    // refills them as the entry moves and never what the operator typed
    // (`levels::auto_owned`).
    let mut levels_auto = use_signal(|| None::<crate::order::levels::AutoLevels>);
    // "Ask the analyst" (DECISIONS 24): the ask, tagged with what it was
    // asked for, and where it stands.
    let mut analyst = use_signal(|| {
        None::<(
            crate::order::levels::LevelsAsk,
            crate::order::analyst::AnalystUi,
        )>
    });
    let analyst_csrf = crate::csrf::use_csrf_token();
    // Whether the operator has picked a protection on this order. Until they
    // do, it follows `default_protection`; after, it is theirs and only
    // `validate_draft` speaks to it (operator decision 2026-08-16: a control
    // that changes itself under the operator is one they stop trusting).
    let mut protection_touched = use_signal(|| false);
    use_effect(use_reactive!(|(seed,)| {
        if let Some((n, d)) = seed {
            if n != *applied_seed.peek() && matches!(*phase.peek(), TicketPhase::Editing) {
                applied_seed.set(n);
                instrument_text.set(None);
                // A seed that names its protection (a trade idea's bracket)
                // keeps it; one that names none (a scanner row) takes the
                // default.
                protection_touched.set(protection_of(&d) != Protection::None);
                levels_auto.set(None);
                analyst.set(None);
                draft.set(d);
            }
        }
    }));
    let choices_for_default = choices.clone();
    use_effect(use_reactive!(|(held,)| {
        let d = draft();
        if *protection_touched.peek() || !matches!(*phase.peek(), TicketPhase::Editing) {
            return;
        }
        let want = default_protection(
            legs_refused(&d, &choices_for_default),
            &d.side,
            held_in(held.as_deref(), &d.instrument_id),
        );
        if protection_of(&d) != want {
            want.apply(&mut draft.write());
        }
    }));

    // The quote strip (operator request, 2026-10-09): the touch the risk
    // check will price this order against, for the instrument the ticket has
    // resolved. A half-typed symbol resolves to nothing and costs no call.
    let choices_for_quote = choices.clone();
    let quote_id = use_memo(move || {
        crate::order::ticket::resolve_choice(&choices_for_quote, &draft().instrument_id)
            .map(|c| c.id)
    });
    // Asked only once the id has held still: typing "AAPL" passes through
    // A.US, AA.US and AAP.US, each a paced broker read on the order path's
    // gate.
    let settled_quote_id =
        crate::components::ui::use_settled(quote_id, crate::order::quote::QUOTE_SETTLE_MS);
    let quote_tick = crate::components::ui::use_tick(crate::order::quote::QUOTE_REFRESH_MS);
    // Each tick asks again only once the previous read has landed. A tick
    // never cancels a read in flight: a slow read (a hung data host, a busy
    // broker gate) still completes and fills core-api's shared cache, instead
    // of being dropped and re-sent every 5 s.
    let mut quote_gen = use_signal(|| 0u64);
    let quote_res = use_resource(move || async move {
        let _ = quote_gen();
        match settled_quote_id() {
            Some(id) => {
                let read = crate::api::market_quote(id.clone())
                    .await
                    .map_err(|e| e.to_string());
                Some((id, read))
            }
            None => None,
        }
    });
    use_effect(move || {
        let _ = quote_tick();
        if *quote_res.state().peek() != UseResourceState::Pending {
            *quote_gen.write() += 1;
        }
    });
    // Read the tick here too, so the quote's age and the stale flag keep
    // counting while a read is slow, rather than freezing at the last answer.
    let _ = quote_tick();
    let quote_clock = crate::components::ui::now_ns();
    // A restarted resource keeps its previous value, so an answer, quote or
    // failure, is used only for the instrument it was asked about.
    let quote_now: Option<Result<crate::api::MarketQuoteView, String>> =
        crate::order::quote::answer_for(quote_id().as_deref(), quote_res().flatten().as_ref());
    let quote_strip = match quote_id() {
        None => crate::order::quote::QuoteStrip::NoInstrument,
        // Still settling on a new id: never the previous instrument's quote.
        Some(id) if settled_quote_id().as_deref() != Some(id.as_str()) => {
            crate::order::quote::QuoteStrip::Loading
        }
        Some(_) => crate::order::quote::quote_strip(quote_now.as_ref(), quote_clock),
    };

    let phase_now = phase();
    let frozen = inputs_disabled(&phase_now);
    let issues = validate_draft(&draft(), &choices);
    let can_review = matches!(phase_now, TicketPhase::Editing) && issues.is_empty();
    let order_type = draft().order_type.clone();
    let wants_limit = matches!(order_type.as_str(), "limit" | "stop_limit");
    let wants_stop = matches!(order_type.as_str(), "stop" | "stop_limit");
    // Extended hours is equity-only and limit-only, which is Alpaca's rule,
    // not ours: it rejects `extended_hours` on anything but a limit order, and
    // crypto has no session to extend. The box is disabled rather than hidden
    // when it does not apply, so the capability stays discoverable instead of
    // appearing and vanishing as the operator changes order type.
    let extended_hours_applies = extended_hours_applies(&draft(), &choices);
    let unregistered =
        crate::order::ticket::is_unregistered_equity(&choices, &draft().instrument_id);

    // Minor 4 (final whole-branch review): "Start a new order" after a
    // SUCCESSFUL placement must not hand back the just-placed order intact --
    // confirming it again would place a second, distinct live order under a
    // fresh key with no dedup. The mutation happens here, where `draft`
    // lives; `OutcomePanel` still only ever receives an `EventHandler<()>`,
    // never the writable `draft` signal itself.
    let first_for_dismiss = first.clone();
    let choices_for_dismiss = choices.clone();
    let on_dismiss_from_outcome = move |_: ()| {
        if should_clear_draft_on_dismiss(&phase()) {
            instrument_text.set(None);
            protection_touched.set(false);
            levels_auto.set(None);
            analyst.set(None);
            draft.set(fresh_draft(&first_for_dismiss, &choices_for_dismiss));
        }
        on_dismiss.call(());
    };

    let mode = crate::components::capabilities::use_capabilities()()
        .and_then(|r| r.ok())
        .map(|v| v.mode);
    let mode_word = crate::components::shell::mode_word(mode.as_deref());
    let is_crypto = crate::order::ticket::resolve_choice(&choices, &draft().instrument_id)
        .is_some_and(|c| c.asset_class == AssetClass::Crypto);
    // Bracket and stop-only are refused by the broker for crypto, out of
    // hours, at an auction and on a fractional or dollar size; the selector
    // disables them there and says why (gap #2). A post-fill stop is what
    // those can still get.
    let legs_refused = legs_refused(&draft(), &choices);
    let protection_now = protection_of(&draft());
    // Suggested bracket levels (`order::levels`): asked on a click, or by the
    // ticket while the levels on it are its own to fill; answered with the
    // ask it was for, used only while that ask still fits.
    let quote_ok: Option<crate::api::MarketQuoteView> =
        quote_now.as_ref().and_then(|r| r.as_ref().ok()).cloned();
    let levels_ask = crate::order::levels::current_ask(
        &draft(),
        &choices,
        quote_ok.as_ref(),
        levels_answer().as_ref().map(|(asked, _)| asked),
    )
    .map_err(|e| e.hint().to_string());
    // The ticket asks by itself while the take-profit and stop-loss are its
    // own to fill (empty, or what it filled last), once the ask has held
    // still: a price being typed passes through several entries.
    let choices_for_auto = choices.clone();
    let auto_want = use_memo(move || {
        let d = draft();
        if !matches!(phase(), TicketPhase::Editing)
            || protection_of(&d) != Protection::Bracket
            || !crate::order::levels::auto_owned(&d, levels_auto().as_ref())
        {
            return None;
        }
        let q =
            crate::order::quote::answer_for(quote_id().as_deref(), quote_res().flatten().as_ref())
                .and_then(|r| r.ok());
        crate::order::levels::current_ask(
            &d,
            &choices_for_auto,
            q.as_ref(),
            levels_answer().as_ref().map(|(asked, _)| asked),
        )
        .ok()
    });
    let settled_auto =
        crate::components::ui::use_settled(auto_want, crate::order::levels::LEVELS_SETTLE_MS);
    let choices_for_auto_use = choices.clone();
    use_effect(move || {
        let want = settled_auto();
        // Read, not peeked: a read that lands re-checks what is wanted now.
        let pending = levels_pending();
        let Some(asked) = want else {
            return;
        };
        if pending
            || auto_want.peek().as_ref() != Some(&asked)
            || levels_answer
                .peek()
                .as_ref()
                .is_some_and(|(a, _)| *a == asked)
        {
            return;
        }
        levels_pending.set(true);
        let choices = choices_for_auto_use.clone();
        spawn(async move {
            let read = crate::api::market_levels(
                asked.instrument_id.clone(),
                asked.side.clone(),
                asked.entry.to_string(),
            )
            .await
            .map_err(|e| e.to_string());
            levels_answer.set(Some((asked.clone(), read.clone())));
            levels_pending.set(false);
            if let Ok(v) = read {
                land_levels(draft, levels_auto, phase, &choices, &asked, &v);
            }
        });
    });
    // Levels the ticket filled for another instrument or side come off, so
    // they never wait on the ticket for a suggestion that may not come.
    use_effect(move || {
        let d = draft();
        if !matches!(*phase.peek(), TicketPhase::Editing) {
            return;
        }
        let last = levels_auto.peek().clone();
        if let Some(cleared) = crate::order::levels::left_behind(&d, last.as_ref()) {
            levels_auto.set(None);
            draft.set(cleared);
        } else if last
            .as_ref()
            .is_some_and(|a| a.instrument_id != d.instrument_id || a.side != d.side)
        {
            // Typed over since: the operator's now, no longer the ticket's.
            levels_auto.set(None);
        }
    });
    let levels_limit_conflict = match levels_answer() {
        Some((asked, Ok(v))) => v
            .stop
            .as_deref()
            .is_some_and(|stop| crate::order::levels::limit_conflicts(&draft(), &asked.side, stop)),
        _ => false,
    };
    let choices_for_ask = choices.clone();
    let choices_for_use = choices.clone();
    let choices_for_analyst = choices.clone();
    let choices_for_analyst_use = choices.clone();
    // The analyst's answer fits while the ticket is still what it was asked
    // for; usable once core-api's check passed it and nothing strands the
    // stop-loss limit.
    let (analyst_stale, analyst_usable) = match analyst() {
        Some((asked, ui)) => {
            let fits = crate::order::levels::still_applies(&draft(), &choices, &asked);
            let usable = match &ui {
                crate::order::analyst::AnalystUi::Final(v) => {
                    crate::order::analyst::apply(&draft(), &choices, &asked, v).is_some()
                }
                _ => false,
            };
            (!fits, usable)
        }
        None => (false, false),
    };
    let side_now = draft().side.clone();
    let is_sell = side_now == "sell";
    let input_class = "mt-1 block w-full rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 text-sm text-slate-900";
    let input_mono = "mt-1 block w-full rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 font-mono text-sm text-slate-900";
    let issue_of = |field: &str| -> Option<String> {
        if frozen {
            None
        } else {
            field_issue(&issues, field)
        }
    };
    let protection_issues: Vec<String> = if frozen {
        Vec::new()
    } else {
        issues
            .iter()
            .filter(|i| matches!(i.field, "protection" | "bracket"))
            .map(|i| i.message.clone())
            .collect()
    };
    let other_issues: Vec<_> = issues
        .iter()
        .filter(|i| !INLINE_FIELDS.contains(&i.field))
        .cloned()
        .collect();

    rsx! {
        // A div, never a form: see the module doc.
        section { class: "rounded-xl border border-slate-200 bg-white p-4", "aria-labelledby": "ticket-h",
            div { class: "mb-3 flex items-center justify-between gap-2",
                h2 { id: "ticket-h", class: "text-base font-semibold text-slate-900", "Order ticket" }
                span { class: crate::components::capabilities::mode_badge_class(mode.as_deref()),
                    "{crate::components::capabilities::mode_badge_label(mode.as_deref())}"
                }
            }

            if let Some(warning) = csrf_warning(csrf_available) {
                p { class: "mb-3 rounded-lg bg-amber-50 p-2 text-xs text-amber-900", role: "status",
                    "{warning}"
                }
            }

            div { role: "group", "aria-label": "Side", class: "mb-3 grid grid-cols-2 gap-1 rounded-lg bg-slate-100 p-1",
                for s in SIDES.iter() {
                    button {
                        key: "{s}",
                        r#type: "button",
                        disabled: frozen,
                        "aria-pressed": if side_now == *s { "true" } else { "false" },
                        class: side_tab_class(s, side_now == *s),
                        onclick: move |_| draft.write().side = s.to_string(),
                        "{crate::components::ui::humanize(s)}"
                    }
                }
            }

            div { class: "grid grid-cols-2 gap-3",
                label { class: "col-span-2 text-[13px] text-slate-600",
                    "Instrument"
                    // A4, and no suffix to type (2026-10-09): `aapl`, `f`,
                    // `btc/usd`. The box keeps what was typed; the draft holds
                    // the canonical id it resolves to, live, and the line
                    // below names it. The box shows that id once committed.
                    input {
                        class: input_mono,
                        r#type: "text",
                        list: "instrument-choices",
                        autocomplete: "off",
                        spellcheck: "false",
                        placeholder: "AAPL, F, BTC/USD",
                        disabled: frozen,
                        value: "{instrument_text().unwrap_or_else(|| draft().instrument_id)}",
                        oninput: {
                            let choices = choices.clone();
                            move |e: Event<FormData>| {
                                let typed = e.value();
                                draft.write().instrument_id =
                                    crate::order::ticket::draft_instrument_id(&choices, &typed);
                                instrument_text.set(Some(typed));
                            }
                        },
                        onchange: {
                            let choices = choices.clone();
                            move |e: Event<FormData>| {
                                if matches!(
                                    crate::order::ticket::resolve_typed(&choices, &e.value()),
                                    crate::order::ticket::TypedInstrument::Resolved { .. }
                                ) {
                                    instrument_text.set(None);
                                }
                            }
                        },
                    }
                    datalist { id: "instrument-choices",
                        for choice in choices.iter() {
                            option { key: "{choice.id}", value: "{choice.id}" }
                        }
                    }
                    InstrumentResolution {
                        resolution: instrument_text().map(|t| crate::order::ticket::resolve_typed(&choices, &t)),
                        frozen,
                        unregistered,
                        issue: issue_of("instrument_id"),
                        on_pick: move |id: String| {
                            draft.write().instrument_id = id;
                            instrument_text.set(None);
                        },
                    }
                }
                div { class: "col-span-2",
                    QuoteLine { strip: quote_strip.clone() }
                }
                label { class: "text-[13px] text-slate-600",
                    "Order type"
                    select {
                        class: input_class,
                        disabled: frozen,
                        value: "{draft().order_type}",
                        onchange: move |e| draft.write().order_type = e.value(),
                        for t in ORDER_TYPES.iter() {
                            option { key: "{t}", value: "{t}", "{crate::components::ui::humanize(t)}" }
                        }
                    }
                }
                label { class: "text-[13px] text-slate-600",
                    "Time in force"
                    select {
                        class: input_class,
                        disabled: frozen,
                        value: "{draft().requested_tif}",
                        onchange: move |e| draft.write().requested_tif = e.value(),
                        for t in TIME_IN_FORCES.iter() {
                            option { key: "{t}", value: "{t}", "{tif_label(t)}" }
                        }
                    }
                    if let Some(hint) = auction_hint(&draft().requested_tif) {
                        p { class: "mt-1 text-xs text-slate-500", "{hint}" }
                    }
                }
                label { class: "text-[13px] text-slate-600",
                    "Size is"
                    select {
                        class: input_class,
                        disabled: frozen,
                        value: match draft().size_mode { SizeMode::Qty => "qty", SizeMode::Notional => "notional" },
                        onchange: move |e| {
                            draft.write().size_mode = if e.value() == "notional" {
                                SizeMode::Notional
                            } else {
                                SizeMode::Qty
                            };
                        },
                        option { key: "qty", value: "qty", "Quantity" }
                        option { key: "notional", value: "notional", "Dollars" }
                    }
                }
                PriceField { label: "Size", field: "size", value: draft().size, frozen, issue: issue_of("size"), on_input: move |v| draft.write().size = v }
                if wants_limit {
                    PriceField { label: "Limit price", field: "limit_price", value: draft().limit_price, frozen, issue: issue_of("limit_price"), on_input: move |v| draft.write().limit_price = v }
                }
                if wants_stop {
                    PriceField { label: "Stop price", field: "stop_price", value: draft().stop_price, frozen, issue: issue_of("stop_price"), on_input: move |v| draft.write().stop_price = v }
                }
            }

            div { class: "mt-4 flex flex-col gap-1.5", role: "group", "aria-labelledby": "prot-label",
                span { id: "prot-label", class: "text-[13px] text-slate-600", "Protection held at the broker" }
                div { class: "grid grid-cols-2 gap-1 rounded-lg bg-slate-100 p-1",
                    for p in Protection::ALL {
                        {
                            let refusal = protection_refusal(p, legs_refused, is_sell, is_crypto);
                            rsx! {
                                button {
                                    key: "{p.label()}",
                                    r#type: "button",
                                    disabled: frozen || refusal.is_some(),
                                    title: refusal.unwrap_or(""),
                                    "aria-pressed": if protection_now == p { "true" } else { "false" },
                                    class: if protection_now == p { "min-h-9 rounded-md bg-white text-[13px] font-medium text-slate-900 shadow-sm disabled:opacity-50" } else { "min-h-9 rounded-md text-[13px] text-slate-600 hover:text-slate-900 disabled:cursor-not-allowed disabled:opacity-40" },
                                    onclick: move |_| {
                                        protection_touched.set(true);
                                        p.apply(&mut draft.write());
                                    },
                                    "{p.label()}"
                                }
                            }
                        }
                    }
                }
                if protection_refusal(protection_now, legs_refused, is_sell, is_crypto).is_none() {
                    p { class: "text-xs text-slate-500", "{protection_hint(protection_now, legs_refused, is_sell, is_crypto)}" }
                }
                // A choice made before the ticket changed (Bracket, then crypto
                // or "At the open") stays selected and is refused at review;
                // say so here, next to the control, not in the list below.
                // Every one of them: validate_draft reports all problems, never
                // just the first, and a dollar-sized bracket "At the open" has
                // two independent refusals.
                if !protection_issues.is_empty() {
                    for (i , msg) in protection_issues.iter().enumerate() {
                        p { key: "{i}", class: "text-xs text-red-700", role: "alert", "{msg}" }
                    }
                } else if let Some(why) = protection_refusal(protection_now, legs_refused, is_sell, is_crypto) {
                    p { class: "text-xs text-red-700", role: "alert", "{why}" }
                }
            }

            if protection_now != Protection::None {
                div { class: "mt-2 grid grid-cols-2 gap-3",
                    if protection_now == Protection::Bracket {
                        PriceField { label: "Take profit", field: "take_profit_price", value: draft().take_profit_price, frozen, issue: issue_of("take_profit_price"), on_input: move |v| draft.write().take_profit_price = v }
                    }
                    PriceField { label: "Stop loss", field: "stop_loss_price", value: draft().stop_loss_price, frozen, issue: issue_of("stop_loss_price"), on_input: move |v| draft.write().stop_loss_price = v }
                    if protection_now.needs_legs() {
                        PriceField { label: "Stop-loss limit (optional)", field: "stop_loss_limit_price", value: draft().stop_loss_limit_price, frozen, issue: issue_of("stop_loss_limit_price"), on_input: move |v| draft.write().stop_loss_limit_price = v }
                    }
                }
                if protection_now == Protection::Bracket {
                    BracketAdvice {
                        ask: levels_ask.clone(),
                        answer: levels_answer(),
                        pending: levels_pending(),
                        frozen,
                        limit_conflict: levels_limit_conflict,
                        on_ask: {
                            // A click measures again: a market order from the
                            // quote now, not the one it was last asked from.
                            let quote_for_ask = quote_ok.clone();
                            move |_| {
                                let Ok(asked) = crate::order::levels::ask_from(&draft.peek(), &choices_for_ask, quote_for_ask.as_ref()) else {
                                    return;
                                };
                                levels_pending.set(true);
                                let choices = choices_for_ask.clone();
                                spawn(async move {
                                    let read = crate::api::market_levels(
                                        asked.instrument_id.clone(),
                                        asked.side.clone(),
                                        asked.entry.to_string(),
                                    )
                                    .await
                                    .map_err(|e| e.to_string());
                                    levels_answer.set(Some((asked.clone(), read.clone())));
                                    levels_pending.set(false);
                                    if let Ok(v) = read {
                                        land_levels(draft, levels_auto, phase, &choices, &asked, &v);
                                    }
                                });
                            }
                        },
                        on_use: move |_| {
                            let current = draft.peek().clone();
                            let Some((asked, Ok(v))) = levels_answer.peek().clone() else {
                                return;
                            };
                            if let Some(next) = crate::order::levels::apply(&current, &choices_for_use, &asked, &v) {
                                levels_auto.set(Some(crate::order::levels::AutoLevels::of(&next)));
                                draft.set(next);
                            }
                        },
                    }
                    AnalystPanel {
                        can_ask: levels_ask.is_ok(),
                        state: analyst(),
                        stale: analyst_stale,
                        frozen,
                        usable: analyst_usable,
                        on_ask: {
                            // Asked as the ticket is now: a market order from
                            // the quote now.
                            let quote_for_analyst = quote_ok.clone();
                            let choices = choices_for_analyst.clone();
                            let token = analyst_csrf.clone();
                            move |_| {
                                let Ok(asked) = crate::order::levels::ask_from(&draft.peek(), &choices, quote_for_analyst.as_ref()) else {
                                    return;
                                };
                                if analyst.peek().as_ref().is_some_and(|(_, ui)| ui.in_flight()) {
                                    return;
                                }
                                analyst.set(Some((asked.clone(), crate::order::analyst::AnalystUi::Asking)));
                                let token = token.clone();
                                spawn(async move {
                                    ask_and_follow(analyst, asked, token).await;
                                });
                            }
                        },
                        on_use: move |_| {
                            let current = draft.peek().clone();
                            let Some((asked, crate::order::analyst::AnalystUi::Final(v))) = analyst.peek().clone() else {
                                return;
                            };
                            if let Some(next) = crate::order::analyst::apply(&current, &choices_for_analyst_use, &asked, &v) {
                                levels_auto.set(Some(crate::order::levels::AutoLevels::kept(&next)));
                                draft.set(next);
                            }
                        },
                    }
                }
                if protection_now.needs_legs() {
                    p { class: "mt-1 text-xs text-slate-500", "Leave the stop-loss limit empty for a plain stop." }
                }
            }

            // Off on every new ticket and never remembered (operator decision,
            // 2026-08-16: "only if I request"). Bots cannot set this at all —
            // core-api refuses it from a service principal.
            label { class: "mt-3 flex items-start gap-2 rounded-lg border border-slate-200 p-2.5 text-[13px] text-slate-800",
                input {
                    r#type: "checkbox",
                    class: "mt-0.5 h-4 w-4 accent-brand",
                    // Always clearable once ticked, even after the order stops
                    // qualifying; otherwise it locks checked.
                    disabled: frozen || (!extended_hours_applies && !draft().extended_hours),
                    checked: draft().extended_hours,
                    onchange: move |e| draft.write().extended_hours = e.checked(),
                }
                span { class: "flex flex-col gap-0.5",
                    "Allow extended hours"
                    span { class: "text-xs text-slate-500",
                        if extended_hours_applies { "Pre-market 04:00–09:30 and after-hours 16:00–20:00 ET." } else { "Needs a limit order on an equity. The broker rejects anything else." }
                    }
                }
            }

            if !other_issues.is_empty() && !frozen {
                ul { class: "mt-3 space-y-1",
                    for i in other_issues.iter() {
                        li { key: "{i.field}:{i.message}", class: "text-xs text-amber-800",
                            // A text node, never dangerous_inner_html.
                            "{i.message}"
                        }
                    }
                }
            }

            div { class: "mt-4 flex flex-col gap-2",
                button {
                    // Never type="submit": Enter twice in a text field must not
                    // be able to place a live order.
                    r#type: "button",
                    disabled: !can_review,
                    class: crate::components::ui::btn_side(&side_now),
                    onclick: move |_| on_review.call(draft()),
                    "Review {side_now} · {mode_word}"
                }
            }

            if let Some(reviewed) = reviewed_of(&phase_now) {
                ReviewPanel {
                    reviewed: reviewed.clone(),
                    quote: quote_now.clone().and_then(|r| r.ok()),
                    now_ns: quote_clock,
                    phase: phase_now.clone(),
                    mode_word: mode_word.to_string(),
                    on_back_to_edit,
                    on_confirm,
                }
            }

            if let TicketPhase::Settled { outcome, .. } = &phase_now {
                OutcomePanel { outcome: outcome.clone(), on_dismiss: on_dismiss_from_outcome }
            }
        }
    }
}

/// A labelled decimal input with its own error line (UI review: validation
/// is attached to the field it is about, with `aria-invalid` and
/// `aria-describedby`, instead of a detached list).
#[component]
fn PriceField(
    label: &'static str,
    field: &'static str,
    value: String,
    frozen: bool,
    issue: Option<String>,
    on_input: EventHandler<String>,
) -> Element {
    let err_id = format!("{field}-err");
    let has_issue = issue.is_some();
    rsx! {
        label { class: if has_issue { "text-[13px] text-red-700" } else { "text-[13px] text-slate-600" },
            "{label}"
            input {
                r#type: "text",
                inputmode: "decimal",
                class: if has_issue { "mt-1 block w-full rounded-lg border border-red-700 bg-white px-2.5 py-1.5 font-mono text-sm text-slate-900" } else { "mt-1 block w-full rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 font-mono text-sm text-slate-900" },
                disabled: frozen,
                "aria-invalid": if has_issue { "true" } else { "false" },
                "aria-describedby": if has_issue { err_id.clone() } else { String::new() },
                value: "{value}",
                oninput: move |e| on_input.call(e.value()),
            }
            if let Some(msg) = issue.clone() {
                span { id: "{err_id}", class: "mt-1 block text-xs", "{msg}" }
            }
        }
    }
}

/// The reviewed snapshot, if the phase has one.
fn reviewed_of(phase: &TicketPhase) -> Option<&ReviewedOrder> {
    match phase {
        TicketPhase::Reviewing(r) | TicketPhase::Submitting(r) => Some(r),
        TicketPhase::Settled { reviewed, .. } => Some(reviewed),
        TicketPhase::Editing => None,
    }
}

/// What will actually be sent, plus the numbers recomputed from it. An inline
/// expanding panel, never an overlay modal — Dioxus 0.7.9 has no focus trap.
/// The review step's estimated-notional line, true to how the server sizes
/// the order: its size cap (`risk/validate.rs::reference_price`) prices a buy
/// limit or stop-limit at the limit price, the same figure shown here; a sell
/// one at the higher of the limit and the live quote's sides, since a sell
/// below the market trades at the market (BACKLOG `F-32`); and a plain stop
/// at the higher of the live quote's sides and the stop price when the quote
/// is two-sided (BACKLOG `F-30`).
pub fn notional_note(order_type: &str, side: &str, n: Decimal) -> String {
    match order_type {
        "limit" | "stop_limit" if side == "sell" => format!(
            "estimated notional {n} = quantity × your limit price; the server's size cap uses the live quote's higher side instead when the market is above your limit"
        ),
        "limit" | "stop_limit" => format!(
            "estimated notional {n} = quantity × your limit price, the figure the server's size cap uses"
        ),
        "stop" => format!(
            "estimated notional {n} at your stop price; the server's size cap uses the higher of your stop and the live quote's sides, which may be more"
        ),
        _ => format!("estimated notional {n}"),
    }
}

/// The ticket's quote strip: bid, ask, spread, mid, the quote's age and
/// source, and the last 1m close. Read-only; nothing here feeds the order.
#[component]
fn QuoteLine(strip: crate::order::quote::QuoteStrip) -> Element {
    use crate::order::quote::QuoteStrip;
    match strip {
        QuoteStrip::NoInstrument => rsx! {},
        QuoteStrip::Loading => rsx! {
            p { class: "text-xs text-slate-400", "Quote …" }
        },
        QuoteStrip::Unavailable(why) => rsx! {
            p { class: "rounded bg-amber-50 px-2 py-1 text-xs text-amber-900", role: "status", "{why}" }
        },
        QuoteStrip::Quoted {
            bid,
            ask,
            spread,
            spread_bps,
            mid,
            age,
            stale,
            crossed,
            source,
            exchanges,
            last,
        } => rsx! {
            div {
                class: "rounded border border-slate-200 bg-slate-50 px-2 py-1.5",
                "aria-label": "Quote",
                div { class: "flex flex-wrap items-baseline gap-x-4 gap-y-1 font-mono text-sm",
                    span { span { class: "text-xs text-slate-500", "Bid " } span { class: "font-semibold text-sell", "{bid}" } }
                    span { span { class: "text-xs text-slate-500", "Ask " } span { class: "font-semibold text-buy", "{ask}" } }
                    span { span { class: "text-xs text-slate-500", "Spread " } "{spread} ({spread_bps})" }
                    span { span { class: "text-xs text-slate-500", "Mid " } "{mid}" }
                }
                p {
                    class: if stale || crossed { "mt-0.5 text-xs text-amber-800" } else { "mt-0.5 text-xs text-slate-500" },
                    title: "The same quote the risk check prices this order against. {exchanges}",
                    "Quote {age} · {source}"
                    if stale {
                        " · stale: while the market is open, the risk check refuses a new order on a quote older than 30s"
                    }
                    if crossed {
                        " · crossed or locked book"
                    }
                    " · {last}"
                }
            }
        },
    }
}

/// The line under the instrument box: which instrument the typed text names,
/// or the two it could name. `resolution` is `None` while the box shows the
/// draft's own id (nothing was typed since).
#[component]
fn InstrumentResolution(
    resolution: Option<crate::order::ticket::TypedInstrument>,
    frozen: bool,
    unregistered: bool,
    issue: Option<String>,
    on_pick: EventHandler<String>,
) -> Element {
    use crate::order::ticket::TypedInstrument;
    let kind = |c: &crate::order::ticket::InstrumentChoice| match c.asset_class {
        AssetClass::Crypto => "crypto",
        _ => "US stock",
    };
    match resolution {
        Some(TypedInstrument::Ambiguous(options)) => {
            let typed = options
                .first()
                .map(|c| {
                    c.id.split(['-', '.'])
                        .next()
                        .unwrap_or_default()
                        .to_string()
                })
                .unwrap_or_default();
            let crypto = options
                .iter()
                .filter(|c| c.asset_class == AssetClass::Crypto)
                .count();
            let prompt = if crypto == 1 && options.len() == 2 {
                format!("{typed} is both a crypto pair and a US stock. Pick one:")
            } else {
                format!("{typed} matches more than one instrument. Pick one:")
            };
            rsx! {
                div { class: "mt-1 text-xs text-slate-700", role: "group",
                    "aria-label": "Which instrument",
                    span { class: "mr-2", "{prompt}" }
                    for c in options {
                        button {
                            key: "{c.id}",
                            r#type: "button",
                            class: "mr-2 rounded border border-slate-300 px-2 py-0.5 font-mono hover:bg-slate-100",
                            disabled: frozen,
                            onclick: {
                                let id = c.id.clone();
                                move |_| on_pick.call(id.clone())
                            },
                            "{c.id} · {kind(&c)}"
                        }
                    }
                }
            }
        }
        Some(TypedInstrument::Resolved { choice, .. }) => rsx! {
            span { class: "mt-1 block text-xs text-slate-500",
                "→ "
                span { class: "font-mono", "{choice.id}" }
                " · {kind(&choice)}"
            }
            if unregistered {
                span { class: "mt-1 block text-xs text-amber-800",
                    "Not in the registry. Opening it needs the operator gate in core-api to be on."
                }
            }
        },
        _ => rsx! {
            if unregistered {
                span { class: "mt-1 block text-xs text-amber-800",
                    "Not in the registry. Opening it needs the operator gate in core-api to be on."
                }
            }
            if let Some(msg) = issue {
                span { class: "mt-1 block text-xs text-red-700", role: "alert", "{msg}" }
            }
        },
    }
}

#[component]
fn ReviewPanel(
    reviewed: ReviewedOrder,
    /// The ticket's current quote for this instrument, for the indicative
    /// market-order cost. Display only: never part of the request.
    quote: Option<crate::api::MarketQuoteView>,
    /// The ticket's clock, re-read on its quote tick, so the indicative
    /// line's quote age keeps counting (this panel is memoized on its props).
    now_ns: i64,
    phase: TicketPhase,
    mode_word: String,
    on_back_to_edit: EventHandler<()>,
    on_confirm: EventHandler<()>,
) -> Element {
    let r = &reviewed.request;
    rsx! {
        div { class: "mt-4 rounded-lg border border-slate-300 bg-slate-50 p-3",
            h3 { class: "mb-2 text-sm font-semibold text-slate-800",
                "This is exactly what will be sent · {mode_word}"
            }
            dl { class: "grid grid-cols-2 gap-x-4 gap-y-1 text-xs sm:grid-cols-3",
                dt { class: "text-slate-500", "Instrument" }
                dd { class: "font-mono", "{r.instrument_id}" }
                dt { class: "text-slate-500", "Side / type" }
                dd { class: "font-mono", "{r.side} {r.order_type}" }
                dt { class: "text-slate-500", "Quantity" }
                dd { class: "font-mono", "{r.qty.clone().unwrap_or_else(|| String::from(\"—\"))}" }
                dt { class: "text-slate-500", "Notional" }
                dd { class: "font-mono", "{r.notional.clone().unwrap_or_else(|| String::from(\"—\"))}" }
                dt { class: "text-slate-500", "Limit / stop" }
                dd { class: "font-mono",
                    "{r.limit_price.clone().unwrap_or_else(|| String::from(\"—\"))} / {r.stop_price.clone().unwrap_or_else(|| String::from(\"—\"))}"
                }
                dt { class: "text-slate-500", "Time in force" }
                dd { class: "font-semibold", "{tif_label(&r.time_in_force)}" }
                dt { class: "text-slate-500", "Order class" }
                dd { class: "font-mono",
                    if r.order_class.is_empty() { "simple" } else { "{r.order_class}" }
                }
                dt { class: "text-slate-500", "Post-fill stop" }
                dd { class: "font-mono", "{r.protective_stop_px.clone().unwrap_or_else(|| String::from(\"—\"))}" }
                dt { class: "text-slate-500", "Order id" }
                dd { class: "font-mono text-slate-500", "{r.client_order_id}" }
            }

            if let Some(note) = tif_note(&reviewed.tif) {
                p { class: "mt-2 rounded bg-amber-50 p-2 text-xs text-amber-900", role: "status",
                    "{note}"
                }
            }

            if let Some(tp) = r.take_profit.as_ref() {
                p { class: "mt-2 text-xs text-slate-600",
                    "Take-profit limit {tp.limit_price}"
                }
            }
            if let Some(sl) = r.stop_loss.as_ref() {
                p { class: "text-xs text-slate-600",
                    "Stop-loss stop {sl.stop_price}"
                    if let Some(lp) = sl.limit_price.as_ref() {
                        ", limit {lp}"
                    } else {
                        " (plain stop)"
                    }
                }
            }

            if let Some(g) = reviewed.geometry.as_ref() {
                {
                    let rr_line = match g.risk_reward {
                        Some(rr) => format!("R:R {rr}"),
                        // Review finding 2: names the ACTUAL cause (stop,
                        // target, or both) rather than hard-coding "stop".
                        None => format!("R:R — ({})", risk_reward_unavailable_reason(g)),
                    };
                    let loss_line = reviewed.max_loss.map(max_loss_line);
                    rsx! {
                        div { class: "mt-2 rounded bg-white p-2 text-xs",
                            p { class: "mb-1 font-semibold text-slate-600",
                                "Recomputed from the prices above — not copied from the form"
                            }
                            p { class: "font-mono",
                                "risk/unit {g.risk_per_unit} · reward/unit {g.reward_per_unit}"
                            }
                            p { class: "font-mono", "{rr_line}" }
                            if let Some(loss_line) = loss_line {
                                p { class: "font-mono", "{loss_line}" }
                            }
                            if let Some(n) = reviewed.estimated_notional {
                                p { class: "font-mono text-slate-500",
                                    "{notional_note(&r.order_type, &r.side, n)}"
                                }
                            }
                            if let Some(w) = geometry_warning(g) {
                                p { class: "mt-1 rounded bg-red-50 p-1 text-red-800", role: "status", "{w}" }
                            }
                            if let Some(w) = entry_outside_bracket_warning(g) {
                                p { class: "mt-1 rounded bg-red-50 p-1 text-red-800", role: "status", "{w}" }
                            }
                        }
                    }
                }
            } else if let Some(loss) = reviewed.max_loss {
                // A lone stop (stop-only or post-fill): no bracket geometry,
                // but the loss to the stop is still recomputed, not typed.
                div { class: "mt-2 rounded bg-white p-2 text-xs",
                    p { class: "mb-1 font-semibold text-slate-600",
                        "Recomputed from the prices above — not copied from the form"
                    }
                    p { class: "font-mono", "{max_loss_line(loss)}" }
                }
            }
            // A plain limit or stop: the notional was computed but, outside a
            // bracket, never shown.
            if reviewed.geometry.is_none() {
                if let Some(n) = reviewed.estimated_notional {
                    p { class: "mt-2 font-mono text-xs text-slate-500",
                        "{notional_note(&r.order_type, &r.side, n)}"
                    }
                }
            }
            if let Some(line) = crate::order::quote::indicative_market_cost(
                r,
                quote.as_ref().filter(|q| q.instrument_id == r.instrument_id),
                now_ns,
            ) {
                p { class: "mt-2 rounded bg-white p-2 font-mono text-xs text-slate-700", "{line}" }
            }

            div { class: "mt-3 flex gap-2",
                button {
                    r#type: "button",
                    // #81: also while the order's fate is unknown -- editing
                    // would mint a fresh key over an order that may be live.
                    disabled: matches!(phase, TicketPhase::Submitting(_)) || fate_unknown(&phase),
                    class: crate::components::ui::BTN_SECONDARY,
                    onclick: move |_| on_back_to_edit.call(()),
                    "Back to edit"
                }
                button {
                    // Never type="submit".
                    r#type: "button",
                    disabled: confirm_disabled(&phase),
                    class: crate::components::ui::btn_side(&r.side),
                    onclick: move |_| on_confirm.call(()),
                    "{submit_label(&phase, r, &mode_word)}"
                }
            }
        }
    }
}

/// The resolved outcome. Never auto-dismisses: it clears only when the
/// operator presses the button.
#[component]
fn OutcomePanel(outcome: SubmitOutcome, on_dismiss: EventHandler<()>) -> Element {
    let (title, class) = outcome_headline(&outcome);
    rsx! {
        div { class: "mt-4 rounded-md p-3 text-sm {class}", role: "status",
            p { class: "font-semibold", "{title}" }
            if let Some(detail) = outcome_detail(&outcome) {
                p { class: "mt-1 font-mono text-xs", "{detail}" }
            }
            match &outcome {
                SubmitOutcome::Placed { client_order_id, broker_order_id } => rsx! {
                    p { class: "mt-1 font-mono text-xs",
                        "order id {client_order_id} · broker {broker_order_id}"
                    }
                },
                SubmitOutcome::Duplicate { client_order_id, .. } => rsx! {
                    p { class: "mt-1 font-mono text-xs", "order id {client_order_id}" }
                },
                SubmitOutcome::Rejected { violations, .. } => rsx! {
                    ul { class: "mt-2 space-y-1",
                        // EVERY violation. The risk engine is not fail-fast and
                        // a 422 routinely carries several.
                        for v in violations.iter() {
                            li { key: "{violation_key(v)}", class: "text-xs",
                                span { class: "font-mono font-semibold", "{v.code}" }
                                " — "
                                // A text node, never dangerous_inner_html.
                                "{v.message}"
                            }
                        }
                    }
                },
                SubmitOutcome::BadClientOrderId { message } => rsx! {
                    p { class: "mt-1 text-xs", "{message}" }
                },
                _ => rsx! {},
            }
            if outcome.is_same_id_retryable() {
                p { class: "mt-2 text-xs",
                    "This order may have reached the broker. Retry with the same order id to \
                     find out before starting another."
                }
            }
            button {
                r#type: "button",
                // #81: a new order mints a fresh key; not while this one's fate
                // is unknown.
                disabled: outcome.is_same_id_retryable(),
                class: "mt-3 rounded-md border border-current px-3 py-1 text-xs font-semibold disabled:opacity-50",
                onclick: move |_| on_dismiss.call(()),
                "Start a new order"
            }
        }
    }
}

/// Send an ask and follow it until it is final, or until a newer ask takes
/// its place on the ticket. Reads every `POLL_MS`, at most `POLL_READS`
/// times: past core-api's queue expiry, so the last read is final.
async fn ask_and_follow(
    mut analyst: Signal<
        Option<(
            crate::order::levels::LevelsAsk,
            crate::order::analyst::AnalystUi,
        )>,
    >,
    asked: crate::order::levels::LevelsAsk,
    token: Option<String>,
) {
    use crate::order::analyst::AnalystUi;
    let sent = crate::api::ask_analyst(
        asked.instrument_id.clone(),
        asked.side.clone(),
        asked.entry.to_string(),
        asked.from_quote,
        token,
    )
    .await;
    let view = match sent {
        Ok(crate::api::AnalystAskOutcome::Queued(v)) => v,
        Ok(crate::api::AnalystAskOutcome::Refused { message, .. }) => {
            analyst.set(Some((asked, AnalystUi::Refused(message))));
            return;
        }
        Ok(crate::api::AnalystAskOutcome::Unreachable) | Err(_) => {
            analyst.set(Some((asked, AnalystUi::Unreachable)));
            return;
        }
    };
    let id = view.id.clone();
    analyst.set(Some((asked.clone(), AnalystUi::from_view(*view))));
    #[cfg(feature = "web")]
    for _ in 0..crate::order::analyst::POLL_READS {
        gloo_timers::future::TimeoutFuture::new(crate::order::analyst::POLL_MS).await;
        // A newer ask, or a final answer, ends this one's reads.
        let still_ours = analyst.peek().as_ref().is_some_and(|(a, ui)| {
            *a == asked && matches!(ui, AnalystUi::Waiting(v) if v.id == id)
        });
        if !still_ours {
            return;
        }
        if let Ok(v) = crate::api::analyst_ask(id.clone()).await {
            let done = !AnalystUi::from_view(v.clone()).in_flight();
            analyst.set(Some((asked.clone(), AnalystUi::from_view(v))));
            if done {
                return;
            }
        }
    }
    #[cfg(not(feature = "web"))]
    let _ = id;
}

/// "Ask the analyst" under the suggested levels (DECISIONS 24): one model
/// call on a click, checked by core-api before anything here offers to use
/// it. The rationale is the analyst's own words, shown as text.
#[component]
fn AnalystPanel(
    can_ask: bool,
    state: Option<(
        crate::order::levels::LevelsAsk,
        crate::order::analyst::AnalystUi,
    )>,
    stale: bool,
    frozen: bool,
    usable: bool,
    on_ask: EventHandler<()>,
    on_use: EventHandler<()>,
) -> Element {
    let in_flight = state.as_ref().is_some_and(|(_, ui)| ui.in_flight());
    let lines = state
        .as_ref()
        .map(|(_, ui)| crate::order::analyst::lines(ui));
    let answered = matches!(
        state.as_ref(),
        Some((_, crate::order::analyst::AnalystUi::Final(v))) if v.proposal.is_some()
    );
    rsx! {
        div { class: "mt-2 rounded-lg border border-slate-200 bg-slate-50 p-2.5 text-xs text-slate-700",
            "aria-label": "The analyst's levels",
            div { class: "flex flex-wrap items-center gap-2",
                button {
                    r#type: "button",
                    class: "rounded border border-slate-300 bg-white px-2 py-0.5 font-semibold hover:bg-slate-100 disabled:opacity-50",
                    disabled: frozen || in_flight || !can_ask,
                    onclick: move |_| on_ask.call(()),
                    if in_flight { "Asking…" } else { "Ask the analyst" }
                }
                span { class: "text-slate-500", "One model call (a few cents), checked before it is offered. Nothing is sent until you submit." }
            }
            if let Some(l) = lines {
                p { class: "mt-1 font-mono text-slate-900", "{l.headline}" }
                if let Some(why) = l.rationale {
                    p { class: "mt-1 text-slate-700", "{why}" }
                }
                for (i, n) in l.notes.iter().enumerate() {
                    p { key: "n{i}", class: "mt-1 text-slate-500", "{n}" }
                }
                if !l.problems.is_empty() {
                    p { class: "mt-1 text-red-700", role: "alert", "Not usable:" }
                    for (i, pr) in l.problems.iter().enumerate() {
                        p { key: "p{i}", class: "text-red-700", "· {pr}" }
                    }
                }
                if stale {
                    p { class: "mt-1 text-amber-800",
                        "The entry, side or instrument changed since: ask again."
                    }
                }
                if answered {
                    button {
                        r#type: "button",
                        class: "mt-1 rounded border border-slate-300 bg-white px-2 py-0.5 font-semibold hover:bg-slate-100 disabled:opacity-50",
                        disabled: frozen || stale || !usable,
                        onclick: move |_| on_use.call(()),
                        "Use the analyst's levels"
                    }
                }
            }
        }
    }
}

/// Fill a suggestion's levels in, if they are still the ticket's to fill: the
/// order is being edited, is still the bracket and ask it was for, and its
/// take-profit and stop-loss are empty or what the ticket filled last
/// (`levels::auto_owned`). What it fills is remembered as the ticket's own.
fn land_levels(
    mut draft: Signal<OrderDraft>,
    mut levels_auto: Signal<Option<crate::order::levels::AutoLevels>>,
    phase: ReadSignal<TicketPhase>,
    choices: &[InstrumentChoice],
    asked: &crate::order::levels::LevelsAsk,
    v: &crate::api::LevelsView,
) {
    let current = draft.peek().clone();
    if !matches!(*phase.peek(), TicketPhase::Editing)
        || protection_of(&current) != Protection::Bracket
        || !crate::order::levels::auto_owned(&current, levels_auto.peek().as_ref())
    {
        return;
    }
    if let Some(next) = crate::order::levels::apply(&current, choices, asked, v) {
        levels_auto.set(Some(crate::order::levels::AutoLevels::of(&next)));
        draft.set(next);
    }
}

/// "Suggest levels" under a bracket's take-profit and stop-loss
/// (`order::levels`). `ask` is what the ticket would ask now, or why it
/// cannot; `answer` is the last answer, tagged with what it was asked for, so
/// an answer for another entry, side or instrument is shown as stale and
/// never used. Using one fills the take-profit and stop-loss only, and is
/// refused while the ticket's stop-loss limit is on the wrong side of the
/// suggested stop (`limit_conflict`).
#[component]
fn BracketAdvice(
    ask: Result<crate::order::levels::LevelsAsk, String>,
    answer: Option<(
        crate::order::levels::LevelsAsk,
        Result<crate::api::LevelsView, String>,
    )>,
    pending: bool,
    frozen: bool,
    #[props(default)] limit_conflict: bool,
    on_ask: EventHandler<()>,
    on_use: EventHandler<()>,
) -> Element {
    let hint = ask.as_ref().err().cloned();
    let cannot_ask = hint.is_some();
    let stale = match (&answer, &ask) {
        (Some((asked, _)), Ok(now)) => asked != now,
        (Some(_), Err(_)) => true,
        _ => false,
    };
    rsx! {
        div { class: "mt-2 rounded-lg border border-slate-200 bg-slate-50 p-2.5 text-xs text-slate-700",
            "aria-label": "Suggested levels",
            div { class: "flex flex-wrap items-center gap-2",
                button {
                    r#type: "button",
                    class: "rounded border border-slate-300 bg-white px-2 py-0.5 font-semibold hover:bg-slate-100 disabled:opacity-50",
                    disabled: frozen || pending || cannot_ask,
                    onclick: move |_| on_ask.call(()),
                    if pending { "Asking…" } else { "Suggest levels" }
                }
                span { class: "text-slate-500", "From recent volatility (ATR), filled in while the prices are empty. Nothing is sent until you submit." }
            }
            if let Some(h) = hint {
                p { class: "mt-1 text-slate-500", "{h}" }
            }
            match answer {
                None => rsx! {},
                // A failure or a "no suggestion" for another ask is not this
                // ask's answer either.
                Some((_, Err(_))) if stale => rsx! {
                    p { class: "mt-1 text-amber-800",
                        "The entry, side or instrument changed since: suggest again."
                    }
                },
                Some((_, Ok(v))) if !v.available && stale => rsx! {
                    p { class: "mt-1 text-amber-800",
                        "The entry, side or instrument changed since: suggest again."
                    }
                },
                Some((_, Err(e))) => rsx! {
                    p { class: "mt-1 text-red-700", role: "alert", "Suggested levels unavailable: {e}" }
                },
                Some((_, Ok(v))) if !v.available => rsx! {
                    p { class: "mt-1 text-slate-600",
                        "No suggestion: {v.unavailable_reason.clone().unwrap_or_default()}"
                    }
                },
                Some((asked, Ok(v))) => {
                    let lines = crate::order::levels::summary(&v, asked.from_quote);
                    let warning = crate::order::levels::gap_warning(&v);
                    let stop = v.stop.clone().unwrap_or_default();
                    let target = v.target.clone().unwrap_or_default();
                    let rr = v.risk_reward.clone().unwrap_or_default();
                    rsx! {
                        p { class: "mt-1 font-mono text-slate-900",
                            "Stop {stop} · Target {target} · R:R {rr} (rechecked)"
                        }
                        for line in lines {
                            p { class: "text-slate-600", "{line}" }
                        }
                        if let Some(w) = warning {
                            p { class: "mt-1 text-amber-800", "{w}" }
                        }
                        if stale {
                            p { class: "mt-1 text-amber-800",
                                "The entry, side or instrument changed since: suggest again."
                            }
                        }
                        if limit_conflict && !stale {
                            p { class: "mt-1 text-amber-800",
                                "Your stop-loss limit is on the wrong side of this stop, so the leg could not fill: clear it or move it first."
                            }
                        }
                        button {
                            r#type: "button",
                            class: "mt-1 rounded border border-slate-300 bg-white px-2 py-0.5 font-semibold hover:bg-slate-100 disabled:opacity-50",
                            disabled: frozen || stale || limit_conflict,
                            onclick: move |_| on_use.call(()),
                            "Use these levels"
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
    use crate::order::request::OrderRequest;
    use contracts::registry::AssetClass;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).expect("a decimal")
    }

    // -- the quote strip and the review step's quote lines (2026-10-09) ----

    fn quote_view(bid: &str, ask: &str, instrument_id: &str) -> crate::api::MarketQuoteView {
        crate::api::MarketQuoteView {
            instrument_id: instrument_id.into(),
            checked_at_ns: 0,
            bid: Some(bid.into()),
            ask: Some(ask.into()),
            quote_ts_ns: Some(crate::components::ui::now_ns() - 2_000_000_000),
            quote_source: Some("broker".into()),
            quote_unavailable: None,
            quote_feed: Some("sip".into()),
            quote_feed_refused: None,
            bid_exchange: None,
            ask_exchange: None,
            last_close: None,
            last_bar_open_ns: None,
            last_unavailable: Some("none_recent".into()),
            last_source: None,
        }
    }

    #[derive(Props, Clone, PartialEq)]
    struct LineHarnessProps {
        resolution: Option<crate::order::ticket::TypedInstrument>,
        frozen: bool,
        unregistered: bool,
        issue: Option<String>,
    }

    #[allow(non_snake_case)]
    fn LineHarness(p: LineHarnessProps) -> Element {
        rsx! {
            InstrumentResolution {
                resolution: p.resolution.clone(),
                frozen: p.frozen,
                unregistered: p.unregistered,
                issue: p.issue.clone(),
                on_pick: move |_: String| {},
            }
        }
    }

    #[derive(Props, Clone, PartialEq)]
    struct AdviceHarnessProps {
        ask: Result<crate::order::levels::LevelsAsk, String>,
        answer: Option<(
            crate::order::levels::LevelsAsk,
            Result<crate::api::LevelsView, String>,
        )>,
        pending: bool,
        frozen: bool,
        limit_conflict: bool,
    }

    #[allow(non_snake_case)]
    fn AdviceHarness(p: AdviceHarnessProps) -> Element {
        rsx! {
            BracketAdvice {
                ask: p.ask.clone(),
                answer: p.answer.clone(),
                pending: p.pending,
                frozen: p.frozen,
                limit_conflict: p.limit_conflict,
                on_ask: move |_| {},
                on_use: move |_| {},
            }
        }
    }

    /// The suggestion panel: why it cannot ask, what an answer says, and an
    /// answer for an older ask shown as stale with nothing to use.
    #[test]
    fn the_levels_panel_shows_the_answer_for_its_own_ask_only() {
        use crate::order::levels::LevelsAsk;
        use crate::testing::render;
        let ask = LevelsAsk {
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            entry: Decimal::from_str("338.2").unwrap(),
            from_quote: false,
        };
        let view = crate::api::LevelsView {
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            entry: "338.2".into(),
            available: true,
            atr14: Some("4.123".into()),
            bars_used: 80,
            bars_through: Some("2026-10-08".into()),
            bars_feed: Some("sip".into()),
            atr_mult: "1".into(),
            reward_mult: "2".into(),
            stop: Some("334.07".into()),
            target: Some("346.46".into()),
            risk_reward: Some("2".into()),
            stop_distance_pct: Some("1.22".into()),
            gap: Some(crate::api::LevelsGap {
                p1_pct: "-3.1".into(),
                p99_pct: Some("2.8".into()),
                sample_count: 752,
            }),
            gap_wider_than_stop: true,
            ..Default::default()
        };
        let panel = |ask: Result<LevelsAsk, String>,
                     answer: Option<(LevelsAsk, Result<crate::api::LevelsView, String>)>,
                     frozen: bool| {
            render(
                AdviceHarness,
                AdviceHarnessProps {
                    ask,
                    answer,
                    pending: false,
                    frozen,
                    limit_conflict: false,
                },
            )
        };

        // A market order before its quote: the hint, and nothing to click.
        let hint = crate::order::levels::NoAsk::NoQuote.hint().to_string();
        let market = panel(Err(hint.clone()), None, false);
        assert!(market.contains("Waiting for a quote"), "{market}");
        assert_eq!(market.matches("disabled=true").count(), 1, "{market}");

        // An answer for this ask: the levels, the bars, the gap warning, and
        // a Use button.
        let fresh = panel(
            Ok(ask.clone()),
            Some((ask.clone(), Ok(view.clone()))),
            false,
        );
        assert!(
            fresh.contains("Stop 334.07 · Target 346.46 · R:R 2 (rechecked)"),
            "{fresh}"
        );
        assert!(
            fresh.contains("80 SIP daily bars through 2026-10-08"),
            "{fresh}"
        );
        assert!(fresh.contains("752 nights"), "{fresh}");
        assert!(fresh.contains("1.22% from the entry"), "{fresh}");
        assert!(fresh.contains("Use these levels"), "{fresh}");
        assert!(!fresh.contains("disabled=true"), "{fresh}");
        assert!(!fresh.contains("changed since"), "{fresh}");

        // The entry moved after asking: stale, and Use is disabled.
        let moved = LevelsAsk {
            entry: Decimal::from_str("338.1").unwrap(),
            ..ask.clone()
        };
        let stale = panel(Ok(moved), Some((ask.clone(), Ok(view.clone()))), false);
        assert!(stale.contains("changed since: suggest again"), "{stale}");
        assert_eq!(stale.matches("disabled=true").count(), 1, "{stale}");

        // Frozen (reviewing, submitting): both buttons disabled.
        let frozen = panel(Ok(ask.clone()), Some((ask.clone(), Ok(view.clone()))), true);
        assert_eq!(frozen.matches("disabled=true").count(), 2, "{frozen}");

        // A failed read, and an answer without levels.
        let failed = panel(
            Ok(ask.clone()),
            Some((ask.clone(), Err("suggested levels unavailable".into()))),
            false,
        );
        assert!(failed.contains("role=\"alert\""), "{failed}");
        let thin = crate::api::LevelsView {
            available: false,
            unavailable_reason: Some("only 9 completed daily bars (15 needed)".into()),
            stop: None,
            target: None,
            ..view.clone()
        };
        let none = panel(
            Ok(ask.clone()),
            Some((ask.clone(), Ok(thin.clone()))),
            false,
        );
        assert!(
            none.contains("No suggestion: only 9 completed daily bars"),
            "{none}"
        );
        assert!(!none.contains("Use these levels"), "{none}");

        // A failure or a "no suggestion" for an older ask is stale too, not
        // shown as this ask's answer.
        let moved = LevelsAsk {
            entry: Decimal::from_str("338.1").unwrap(),
            ..ask.clone()
        };
        for old in [Err("suggested levels unavailable".to_string()), Ok(thin)] {
            let out = panel(Ok(moved.clone()), Some((ask.clone(), old)), false);
            assert!(out.contains("changed since: suggest again"), "{out}");
            assert!(
                !out.contains("Suggested levels unavailable") && !out.contains("No suggestion"),
                "{out}"
            );
        }

        // The ticket's stop-loss limit sits on the wrong side of the new
        // stop: said, and Use is disabled.
        let conflict = render(
            AdviceHarness,
            AdviceHarnessProps {
                ask: Ok(ask.clone()),
                answer: Some((ask, Ok(view))),
                pending: false,
                frozen: false,
                limit_conflict: true,
            },
        );
        assert!(
            conflict.contains("stop-loss limit is on the wrong side"),
            "{conflict}"
        );
        assert_eq!(conflict.matches("disabled=true").count(), 1, "{conflict}");
    }

    /// The line under the instrument box: the instrument a bare ticker
    /// names, or a choice where it names two, never an error for a choice.
    #[test]
    fn the_instrument_line_names_the_resolution_or_offers_the_choice() {
        use crate::order::ticket::{instrument_choices, resolve_typed};
        use crate::testing::render;
        let choices = instrument_choices();
        let line = |typed: &str, unregistered: bool, frozen: bool| {
            render(
                LineHarness,
                LineHarnessProps {
                    resolution: Some(resolve_typed(&choices, typed)),
                    frozen,
                    unregistered,
                    issue: None,
                },
            )
        };
        let aapl = line("aapl", false, false);
        assert!(
            aapl.contains("AAPL.US") && aapl.contains("US stock"),
            "{aapl}"
        );
        let f = line("f", true, false);
        assert!(
            f.contains("F.US") && f.contains("Not in the registry"),
            "{f}"
        );
        let btc_pair = line("btc/usd", false, false);
        assert!(
            btc_pair.contains("BTC-USD.X") && btc_pair.contains("crypto"),
            "{btc_pair}"
        );
        let btc = line("btc", false, false);
        assert!(
            btc.contains("BTC is both a crypto pair and a US stock"),
            "{btc}"
        );
        assert_eq!(btc.matches("type=\"button\"").count(), 2, "{btc}");
        assert!(
            btc.contains("BTC-USD.X · crypto") && btc.contains("BTC.US · US stock"),
            "{btc}"
        );
        assert!(
            !btc.contains("role=\"alert\""),
            "a choice is not an error: {btc}"
        );
        let frozen = line("btc", false, true);
        assert_eq!(frozen.matches("disabled").count(), 2, "{frozen}");
        // Two pairs on one base and the stock: every option, a generic prompt.
        let mut eth_choices = instrument_choices();
        eth_choices.push(crate::order::ticket::InstrumentChoice {
            id: "ETH-BTC.X".into(),
            asset_class: AssetClass::Crypto,
        });
        let eth = render(
            LineHarness,
            LineHarnessProps {
                resolution: Some(resolve_typed(&eth_choices, "eth")),
                frozen: false,
                unregistered: false,
                issue: None,
            },
        );
        assert!(
            eth.contains("ETH matches more than one instrument"),
            "{eth}"
        );
        assert_eq!(eth.matches("type=\"button\"").count(), 3, "{eth}");
        // Nothing typed since: only the existing issue, if any.
        let none = render(
            LineHarness,
            LineHarnessProps {
                resolution: None,
                frozen: false,
                unregistered: false,
                issue: Some("unknown instrument \"NOPE\"".into()),
            },
        );
        assert!(
            none.contains("role=\"alert\"") && none.contains("NOPE"),
            "{none}"
        );
    }

    #[test]
    fn the_quote_strip_renders_each_state() {
        use crate::order::quote::QuoteStrip;
        use crate::testing::render;
        let quoted = QuoteStrip::Quoted {
            bid: "334.60".into(),
            ask: "334.64".into(),
            spread: "0.04".into(),
            spread_bps: "1.2 bps".into(),
            mid: "334.62".into(),
            age: "3s old".into(),
            stale: false,
            crossed: false,
            source: "SIP NBBO, broker latest quote".into(),
            exchanges: "Bid on exchange Q, ask on P (Alpaca codes; V is IEX).".into(),
            last: "Last 1m close 334.58 (IEX, 40s old)".into(),
        };
        let out = render(
            QuoteLine,
            QuoteLineProps {
                strip: quoted.clone(),
            },
        );
        for want in [
            "334.60",
            "334.64",
            "0.04 (1.2 bps)",
            "334.62",
            "Quote 3s old · SIP NBBO, broker latest quote",
            "Last 1m close 334.58 (IEX, 40s old)",
            "Bid on exchange Q, ask on P",
        ] {
            assert!(out.contains(want), "{want}: {out}");
        }
        assert!(!out.contains("stale"), "{out}");
        let QuoteStrip::Quoted {
            bid,
            ask,
            spread,
            spread_bps,
            mid,
            age,
            source,
            exchanges,
            last,
            ..
        } = quoted
        else {
            unreachable!()
        };
        let stale = render(
            QuoteLine,
            QuoteLineProps {
                strip: QuoteStrip::Quoted {
                    bid,
                    ask,
                    spread,
                    spread_bps,
                    mid,
                    age,
                    stale: true,
                    crossed: false,
                    source,
                    exchanges,
                    last,
                },
            },
        );
        assert!(
            stale.contains("refuses a new order on a quote older than 30s"),
            "{stale}"
        );
        let none = render(
            QuoteLine,
            QuoteLineProps {
                strip: QuoteStrip::Unavailable("No quote: the broker could not be read.".into()),
            },
        );
        assert!(
            none.contains("role=\"status\"") && none.contains("the broker could not be read"),
            "{none}"
        );
        assert_eq!(
            render(
                QuoteLine,
                QuoteLineProps {
                    strip: QuoteStrip::NoInstrument
                }
            )
            .trim(),
            ""
        );
    }

    #[derive(Props, Clone, PartialEq)]
    struct ReviewHarnessProps {
        reviewed: ReviewedOrder,
        quote: Option<crate::api::MarketQuoteView>,
    }

    #[allow(non_snake_case)]
    fn ReviewHarness(p: ReviewHarnessProps) -> Element {
        rsx! {
            ReviewPanel {
                reviewed: p.reviewed.clone(),
                quote: p.quote.clone(),
                now_ns: crate::components::ui::now_ns(),
                phase: TicketPhase::Reviewing(p.reviewed.clone()),
                mode_word: "Paper".to_string(),
                on_back_to_edit: move |_| {},
                on_confirm: move |_| {},
            }
        }
    }

    #[test]
    fn a_market_review_shows_an_indicative_cost_from_the_quote() {
        let mut r = reviewed();
        r.request.instrument_id = "AAPL.US".into();
        r.request.qty = Some("2".into());
        let out = crate::testing::render(
            ReviewHarness,
            ReviewHarnessProps {
                reviewed: r.clone(),
                quote: Some(quote_view("334.60", "334.64", "AAPL.US")),
            },
        );
        assert!(out.contains("≈ $669.28 at the ask 334.64"), "{out}");
        assert!(out.contains("not sent"), "{out}");
        // Another instrument's quote is never used, and no quote means no line.
        let other = crate::testing::render(
            ReviewHarness,
            ReviewHarnessProps {
                reviewed: r.clone(),
                quote: Some(quote_view("1", "2", "BTC-USD.X")),
            },
        );
        assert!(!other.contains("≈"), "{other}");
        let none = crate::testing::render(
            ReviewHarness,
            ReviewHarnessProps {
                reviewed: r,
                quote: None,
            },
        );
        assert!(!none.contains("≈"), "{none}");
    }

    #[test]
    fn the_notional_note_says_how_the_server_sizes_each_order_type() {
        let n = d("3345.00");
        assert!(notional_note("limit", "buy", n).contains("the figure the server's size cap uses"));
        assert!(notional_note("stop_limit", "buy", n).contains("your limit price"));
        let sell = notional_note("limit", "sell", n);
        assert!(
            sell.contains("your limit price") && sell.contains("the market is above your limit"),
            "{sell}"
        );
        assert!(
            !sell.contains("the figure the server's size cap uses"),
            "{sell}"
        );
        let stop = notional_note("stop", "buy", n);
        assert!(
            stop.contains("at your stop price") && stop.contains("the live quote's sides"),
            "{stop}"
        );
        assert!(!notional_note("limit", "buy", n).contains("may differ"));
    }

    /// A plain limit's notional was computed but, outside a bracket, never
    /// shown.
    #[test]
    fn a_plain_limit_review_shows_its_estimated_notional() {
        let mut r = reviewed();
        r.request.order_type = "limit".into();
        r.request.limit_price = Some("334.50".into());
        r.estimated_notional = Some(d("0.3345"));
        let out = crate::testing::render(
            ReviewHarness,
            ReviewHarnessProps {
                reviewed: r,
                quote: None,
            },
        );
        assert!(
            out.contains("estimated notional 0.3345 = quantity × your limit price"),
            "{out}"
        );
    }

    fn reviewed() -> ReviewedOrder {
        ReviewedOrder {
            request: OrderRequest {
                extended_hours: false,
                instrument_id: "BTC-USD.X".into(),
                side: "buy".into(),
                order_type: "market".into(),
                order_class: String::new(),
                qty: Some("0.001".into()),
                notional: None,
                limit_price: None,
                stop_price: None,
                take_profit: None,
                stop_loss: None,
                time_in_force: "gtc".into(),
                client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
                idea_id: None,
                protective_stop_px: None,
            },
            tif: DerivedTif {
                effective: "gtc".into(),
                coerced_from: Some("day".into()),
            },
            asset_class: AssetClass::Crypto,
            geometry: None,
            estimated_notional: None,
            max_loss: None,
        }
    }

    #[test]
    fn a_coerced_time_in_force_is_called_out_by_name() {
        // Spec finding I4. The panel must not merely show "gtc" -- it has to
        // say the operator asked for something else and did not get it.
        let note = tif_note(&DerivedTif {
            effective: "gtc".into(),
            coerced_from: Some("day".into()),
        })
        .expect("a note");
        assert!(note.contains("gtc"), "{note}");
        assert!(note.contains("day"), "{note}");
        assert!(note.to_lowercase().contains("crypto"), "{note}");
    }

    #[test]
    fn an_uncoerced_time_in_force_gets_no_note() {
        assert_eq!(
            tif_note(&DerivedTif {
                effective: "day".into(),
                coerced_from: None,
            }),
            None
        );
    }

    #[test]
    fn inverted_geometry_is_warned_about_and_sane_geometry_is_not() {
        let sane = RecomputedGeometry {
            risk_per_unit: d("5"),
            reward_per_unit: d("10"),
            risk_reward: Some(d("2")),
            inverted: false,
            entry_outside_bracket: false,
        };
        let inverted = RecomputedGeometry {
            inverted: true,
            ..sane.clone()
        };
        assert_eq!(geometry_warning(&sane), None);
        assert!(geometry_warning(&inverted).is_some());
    }

    // ---- review finding 2 (final whole-branch review): entry_outside_bracket
    // ---- is now surfaced as its own warning, and the two flags are never
    // ---- collapsed into one.

    fn sane_geometry() -> RecomputedGeometry {
        RecomputedGeometry {
            risk_per_unit: d("5"),
            reward_per_unit: d("10"),
            risk_reward: Some(d("2")),
            inverted: false,
            entry_outside_bracket: false,
        }
    }

    #[test]
    fn sane_geometry_gets_neither_warning() {
        let g = sane_geometry();
        assert_eq!(geometry_warning(&g), None);
        assert_eq!(entry_outside_bracket_warning(&g), None);
    }

    #[test]
    fn inverted_alone_warns_only_the_inverted_check() {
        let g = RecomputedGeometry {
            inverted: true,
            entry_outside_bracket: false,
            ..sane_geometry()
        };
        assert!(geometry_warning(&g).is_some());
        assert_eq!(
            entry_outside_bracket_warning(&g),
            None,
            "inverted alone must not also trip the entry-outside-bracket warning"
        );
    }

    #[test]
    fn entry_outside_bracket_alone_warns_only_that_check() {
        // The exact shape from geometry.rs's
        // buy_entry_priced_above_its_own_target fixture: legs correctly
        // ordered relative to each other (inverted == false), but entry
        // itself sits beyond the target.
        let g = RecomputedGeometry {
            risk_per_unit: d("105"),
            reward_per_unit: d("-90"),
            risk_reward: None,
            inverted: false,
            entry_outside_bracket: true,
        };
        assert_eq!(
            geometry_warning(&g),
            None,
            "entry-outside-bracket alone must not also trip the inverted warning"
        );
        let warning = entry_outside_bracket_warning(&g).expect("a warning");
        assert!(warning.contains("take-profit"), "{warning}");
        assert!(
            !warning.to_lowercase().contains("stop is"),
            "must not blame the stop when only the target is bad: {warning}"
        );
    }

    #[test]
    fn both_inverted_and_entry_outside_bracket_produce_two_distinct_warnings() {
        let g = RecomputedGeometry {
            risk_per_unit: d("-5"),
            reward_per_unit: d("-10"),
            risk_reward: None,
            inverted: true,
            entry_outside_bracket: true,
        };
        let inverted_warning = geometry_warning(&g).expect("an inverted warning");
        let entry_warning = entry_outside_bracket_warning(&g).expect("an entry warning");
        assert_ne!(
            inverted_warning, entry_warning,
            "the two warnings must never collapse into identical text"
        );
    }

    #[test]
    fn a_negative_max_loss_line_says_it_is_a_loss_never_a_gain() {
        // Review finding 2: "worst case at the stop -50" with no label reads
        // as a negative number that could be misread as a gain.
        let line = max_loss_line(d("-50"));
        assert!(line.contains("-50"), "{line}");
        assert!(line.to_lowercase().contains("loss"), "{line}");
        assert!(line.to_lowercase().contains("never a gain"), "{line}");
    }

    #[test]
    fn a_positive_max_loss_line_needs_no_extra_clarification() {
        let line = max_loss_line(d("50"));
        assert!(line.contains("50"), "{line}");
        assert!(!line.to_lowercase().contains("gain"), "{line}");
    }

    #[test]
    fn a_zero_max_loss_line_is_not_flagged_as_a_loss() {
        let line = max_loss_line(d("0"));
        assert!(!line.to_lowercase().contains("loss"), "{line}");
    }

    #[test]
    fn inputs_are_live_only_while_editing() {
        // The reviewed order is a snapshot by value; letting the form stay
        // editable behind it would let an operator confirm something they
        // never read.
        assert!(!inputs_disabled(&TicketPhase::Editing));
        assert!(inputs_disabled(&TicketPhase::Reviewing(reviewed())));
        assert!(inputs_disabled(&TicketPhase::Submitting(reviewed())));
        assert!(inputs_disabled(&TicketPhase::Settled {
            reviewed: reviewed(),
            outcome: SubmitOutcome::Unreachable,
        }));
    }

    #[test]
    fn the_confirm_button_is_disabled_whenever_a_submission_is_in_flight() {
        // Belt to the guard's braces. `disabled:` alone is NOT the guard --
        // it only takes effect after a re-render -- so this is display, and
        // order::state::begin_submit is correctness.
        assert!(!confirm_disabled(&TicketPhase::Reviewing(reviewed())));
        assert!(confirm_disabled(&TicketPhase::Submitting(reviewed())));
        assert!(confirm_disabled(&TicketPhase::Editing));
        assert_eq!(
            confirm_label(&TicketPhase::Submitting(reviewed())),
            "Placing…"
        );
        assert_eq!(
            confirm_label(&TicketPhase::Reviewing(reviewed())),
            "Place order"
        );
    }

    #[test]
    fn a_retryable_settled_phase_re_enables_confirm_with_a_retry_label() {
        // The one sanctioned id reuse: a byte-identical resend after an
        // ambiguous failure. The label must say the key is reused, or an
        // operator will not understand why a "retry" is safe after a 502.
        let phase = TicketPhase::Settled {
            reviewed: reviewed(),
            outcome: SubmitOutcome::Failed {
                code: "bad_gateway".into(),
            },
        };
        assert!(!confirm_disabled(&phase));
        assert!(confirm_label(&phase).to_lowercase().contains("retry"));
    }

    #[test]
    fn a_resumed_phase_re_enables_confirm_with_a_retry_label_and_is_not_a_success() {
        // IMPORTANT 1: a remount that found a persisted in-flight order must
        // present exactly the same "safe to retry with the same key" posture
        // as a Failed/Unreachable settle -- never a claim that it succeeded.
        let phase = TicketPhase::Settled {
            reviewed: reviewed(),
            outcome: SubmitOutcome::Resumed,
        };
        assert!(!confirm_disabled(&phase));
        assert!(confirm_label(&phase).to_lowercase().contains("retry"));
        let (title, class) = outcome_headline(&SubmitOutcome::Resumed);
        assert!(title.to_lowercase().contains("may"), "{title}");
        assert_ne!(
            class,
            outcome_headline(&SubmitOutcome::Placed {
                client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
                broker_order_id: "b-1".into(),
            })
            .1,
            "a resumed-but-unconfirmed order must not be styled as a success"
        );
    }

    #[test]
    fn start_a_new_order_clears_the_draft_only_after_a_genuine_success() {
        // Minor 4. Confirming an unchanged draft again after a Placed or
        // Duplicate would place a SECOND, distinct live order under a fresh
        // key with no dedup. A non-success settlement placed nothing, so the
        // draft is left alone there -- the operator can fix one field and
        // resubmit without retyping the whole order.
        assert!(should_clear_draft_on_dismiss(&TicketPhase::Settled {
            reviewed: reviewed(),
            outcome: SubmitOutcome::Placed {
                client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
                broker_order_id: "b-1".into(),
            },
        }));
        assert!(should_clear_draft_on_dismiss(&TicketPhase::Settled {
            reviewed: reviewed(),
            outcome: SubmitOutcome::Duplicate {
                client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
                prior_status: "submitted".into(),
                broker_order_id: Some("b-1".into()),
            },
        }));
        assert!(!should_clear_draft_on_dismiss(&TicketPhase::Settled {
            reviewed: reviewed(),
            outcome: SubmitOutcome::Rejected {
                client_order_id: None,
                violations: vec![],
            },
        }));
        assert!(!should_clear_draft_on_dismiss(&TicketPhase::Settled {
            reviewed: reviewed(),
            outcome: SubmitOutcome::Unreachable,
        }));
        assert!(!should_clear_draft_on_dismiss(&TicketPhase::Editing));
    }

    #[test]
    fn a_duplicate_reads_as_success_not_as_an_error() {
        // 200 {"duplicate": true} means the idempotency key worked and NO
        // second order was placed. Styling it as a failure would teach the
        // operator to retry, which is the exact behavior the key exists to
        // make unnecessary.
        let (placed_title, placed_class) = outcome_headline(&SubmitOutcome::Placed {
            client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
            broker_order_id: "b-1".into(),
        });
        let (dup_title, dup_class) = outcome_headline(&SubmitOutcome::Duplicate {
            client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
            prior_status: "submitted".into(),
            broker_order_id: Some("b-1".into()),
        });
        assert_eq!(
            dup_class, placed_class,
            "a duplicate is styled as a success"
        );
        assert_ne!(dup_title, placed_title, "but it says something different");
        let (_, rejected_class) = outcome_headline(&SubmitOutcome::Rejected {
            client_order_id: None,
            violations: vec![],
        });
        assert_ne!(dup_class, rejected_class);
    }

    #[test]
    fn an_ambiguous_failure_says_the_order_may_have_reached_the_broker() {
        // submit_order marks the submission failed and returns 502 on ANY
        // place_order error, including a timeout where the order DID reach
        // Alpaca. "Failed" on its own would be a lie an operator acts on.
        for outcome in [
            SubmitOutcome::Failed {
                code: "bad_gateway".into(),
            },
            SubmitOutcome::Unreachable,
        ] {
            let (title, _) = outcome_headline(&outcome);
            assert!(
                title.to_lowercase().contains("may"),
                "must not claim the order definitely did not happen: {title}"
            );
        }
    }

    #[test]
    fn outcome_detail_carries_a_code_and_never_an_internal_message() {
        assert_eq!(
            outcome_detail(&SubmitOutcome::Refused {
                code: "bad_request".into()
            })
            .as_deref(),
            Some("bad_request")
        );
        assert_eq!(
            outcome_detail(&SubmitOutcome::Failed {
                code: "bad_gateway".into()
            })
            .as_deref(),
            Some("bad_gateway")
        );
        // A duplicate's detail is the PRIOR submission's status, which the
        // operator has to see: "already submitted" plus "prior status:
        // rejected" is a very different fact from "already submitted".
        assert_eq!(
            outcome_detail(&SubmitOutcome::Duplicate {
                client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
                prior_status: "rejected".into(),
                broker_order_id: None,
            })
            .as_deref(),
            Some("rejected")
        );
        assert_eq!(outcome_detail(&SubmitOutcome::SessionExpired), None);
    }

    #[test]
    fn a_missing_csrf_token_warns_but_never_reads_as_a_blocked_submission() {
        assert_eq!(csrf_warning(true), None);
        let w = csrf_warning(false).expect("a warning");
        assert!(!w.to_lowercase().contains("disabled"), "{w}");
    }

    #[test]
    fn violations_key_on_their_content_never_on_a_row_index() {
        let a = Violation {
            code: "missing_price".into(),
            message: "limit order requires limit_price".into(),
        };
        let b = Violation {
            code: "missing_price".into(),
            message: "stop_limit requires stop_price".into(),
        };
        assert_ne!(violation_key(&a), violation_key(&b));
        assert_eq!(violation_key(&a), violation_key(&a.clone()));
    }

    // -- the default protection (operator request 2026-10-19) ---------------

    /// A bracket wherever the order can carry one; none where the broker
    /// takes no legs, or where the order trades against what is held.
    #[test]
    fn the_ticket_starts_as_a_bracket_where_one_can_be_carried() {
        use Held::*;
        assert_eq!(default_protection(false, "buy", Flat), Protection::Bracket);
        assert_eq!(default_protection(false, "buy", Long), Protection::Bracket);
        assert_eq!(
            default_protection(false, "buy", Unknown),
            Protection::Bracket
        );
        assert_eq!(default_protection(false, "sell", Flat), Protection::Bracket);
        // A sell from a long, or one that cannot be ruled out, trims it; a
        // buy against a short covers it. Either bracket's legs would trade
        // back into the position the order leaves.
        assert_eq!(default_protection(false, "sell", Long), Protection::None);
        assert_eq!(default_protection(false, "sell", Unknown), Protection::None);
        assert_eq!(default_protection(false, "buy", Short), Protection::None);
        assert_eq!(
            default_protection(false, "sell", Short),
            Protection::Bracket
        );
        // No legs at the broker: no protection by default.
        for side in ["buy", "sell"] {
            for held in [Flat, Long, Short, Unknown] {
                assert_eq!(default_protection(true, side, held), Protection::None);
            }
        }
    }

    #[test]
    fn the_legs_rule_names_every_order_the_broker_takes_no_legs_on() {
        let c = instrument_choices();
        let mut d = OrderDraft::blank("AAPL.US");
        d.size = "3".into();
        assert!(!legs_refused(&d, &c));
        let mut crypto = d.clone();
        crypto.instrument_id = "BTC-USD.X".into();
        assert!(legs_refused(&crypto, &c));
        let mut frac = d.clone();
        frac.size = "0.5".into();
        assert!(legs_refused(&frac, &c));
        let mut dollars = d.clone();
        dollars.size_mode = SizeMode::Notional;
        assert!(legs_refused(&dollars, &c));
        for tif in ["opg", "cls"] {
            let mut auction = d.clone();
            auction.requested_tif = tif.into();
            assert!(legs_refused(&auction, &c), "{tif}");
        }
        // Extended hours only where it applies: a limit order.
        let mut ext = d.clone();
        ext.extended_hours = true;
        assert!(!legs_refused(&ext, &c), "a market order ignores the box");
        ext.order_type = "limit".into();
        assert!(legs_refused(&ext, &c));
    }

    #[test]
    fn the_holdings_are_read_off_the_brokers_positions() {
        let row = |id: &str, qty: &str, side: Option<&str>| crate::api::PositionView {
            instrument_id: id.into(),
            qty: qty.into(),
            avg_price: "1".into(),
            side: side.map(str::to_string),
            ..Default::default()
        };
        let held = held_from(&[
            row("AAPL.US", "34", Some("long")),
            row("SPY.US", "-5", None),
            row("F.US", "3", Some("short")),
            row("SOXL.US", "0", Some("long")),
            row("X.US", "abc", None),
        ]);
        assert_eq!(
            held,
            vec![
                ("AAPL.US".to_string(), true),
                ("SPY.US".to_string(), false),
                ("F.US".to_string(), false),
            ]
        );
        assert_eq!(held_in(Some(&held), "AAPL.US"), Held::Long);
        assert_eq!(held_in(Some(&held), "SPY.US"), Held::Short);
        assert_eq!(held_in(Some(&held), "SOXL.US"), Held::Flat);
        assert_eq!(held_in(None, "AAPL.US"), Held::Unknown);
    }

    #[test]
    fn a_new_ticket_is_a_bracket_unless_its_instrument_takes_no_legs() {
        let c = instrument_choices();
        let d = fresh_draft("AAPL.US", &c);
        assert_eq!(protection_of(&d), Protection::Bracket);
        assert_eq!((d.side.as_str(), d.order_type.as_str()), ("buy", "market"));
        assert_eq!(
            protection_of(&fresh_draft("BTC-USD.X", &c)),
            Protection::None
        );
    }

    // -- "Ask the analyst" (DECISIONS 24) ------------------------------------

    #[derive(Props, Clone, PartialEq)]
    struct AnalystHarnessProps {
        can_ask: bool,
        state: Option<(
            crate::order::levels::LevelsAsk,
            crate::order::analyst::AnalystUi,
        )>,
        stale: bool,
        usable: bool,
    }

    #[allow(non_snake_case)]
    fn AnalystHarness(p: AnalystHarnessProps) -> Element {
        rsx! {
            AnalystPanel {
                can_ask: p.can_ask,
                state: p.state.clone(),
                stale: p.stale,
                frozen: false,
                usable: p.usable,
                on_ask: move |_| {},
                on_use: move |_| {},
            }
        }
    }

    /// The panel offers an answer only when it can be used, and says why not.
    #[test]
    fn the_analyst_panel_offers_only_a_usable_current_answer() {
        use crate::order::analyst::AnalystUi;
        use crate::testing::render;
        use contracts::levels_ask::{AnalystAskView, AnalystCheck, AnalystProposal};
        let asked = crate::order::levels::LevelsAsk {
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            entry: Decimal::from(100),
            from_quote: false,
        };
        let view = |ok: bool| AnalystAskView {
            id: "la_x".into(),
            status: "done".into(),
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            entry: Decimal::from(100),
            from_quote: false,
            created_at_ns: 0,
            proposal: Some(AnalystProposal {
                stop: Decimal::from(97),
                target: Decimal::from(106),
                stated_risk_reward: None,
                rationale: "<b>under the 3-day low</b>".into(),
            }),
            model: None,
            check: Some(AnalystCheck {
                ok,
                reasons: if ok {
                    vec![]
                } else {
                    vec!["reward/risk 1.2 is below 1.5".into()]
                },
                risk_reward: Some(Decimal::from(2)),
                ..AnalystCheck::default()
            }),
            error: None,
            cost_usd: None,
        };
        let panel = |state, stale, usable| {
            render(
                AnalystHarness,
                AnalystHarnessProps {
                    can_ask: true,
                    state,
                    stale,
                    usable,
                },
            )
        };
        // Nothing asked yet: only the button.
        let idle = panel(None, false, false);
        assert!(idle.contains("Ask the analyst"), "{idle}");
        assert!(!idle.contains("disabled=true"), "{idle}");
        // A usable answer: the levels, the rationale as text, and Use.
        let ok = panel(
            Some((asked.clone(), AnalystUi::Final(view(true)))),
            false,
            true,
        );
        assert!(
            ok.contains("Analyst: Stop 97 · Target 106 · R:R 2 (rechecked)"),
            "{ok}"
        );
        assert!(
            ok.contains("&#60;b&#62;under the 3-day low&#60;/b&#62;"),
            "escaped text: {ok}"
        );
        assert!(ok.contains("Use the analyst&#39;s levels"), "{ok}");
        assert!(!ok.contains("disabled=true"), "{ok}");
        // core-api refused it: why, and Use disabled.
        let bad = panel(
            Some((asked.clone(), AnalystUi::Final(view(false)))),
            false,
            false,
        );
        assert!(
            bad.contains("Not usable:") && bad.contains("below 1.5"),
            "{bad}"
        );
        assert_eq!(bad.matches("disabled=true").count(), 1, "{bad}");
        // The ticket moved since: say so, and Use disabled.
        let stale = panel(
            Some((asked.clone(), AnalystUi::Final(view(true)))),
            true,
            false,
        );
        assert!(stale.contains("changed since: ask again"), "{stale}");
        // In flight: the button waits.
        let waiting = panel(Some((asked, AnalystUi::Asking)), false, false);
        assert!(waiting.contains("Asking…"), "{waiting}");
        assert_eq!(waiting.matches("disabled=true").count(), 1, "{waiting}");
    }
}
