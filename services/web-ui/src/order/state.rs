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
    /// `risk_per_unit * qty`. `None` whenever `geometry` is.
    pub max_loss: Option<Decimal>,
}

/// The one price in the request an operator actually named. `market` orders
/// name none, and no reference price is invented for them — a number on the
/// review panel that no rule derived is exactly the "stated number" this
/// branch refuses to show.
fn entry_price(request: &OrderRequest) -> Option<Decimal> {
    let raw = match request.order_type.as_str() {
        "limit" | "stop_limit" => request.limit_price.as_deref(),
        "stop" => request.stop_price.as_deref(),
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
    let Some(choice) = choices.iter().find(|c| c.id == d.instrument_id.trim()) else {
        return Err(vec![DraftIssue {
            field: "instrument_id",
            message: "unknown instrument".into(),
        }]);
    };

    let client_order_id = new_client_order_id();
    if !crate::order::id::is_valid_client_order_id(&client_order_id) {
        // Only reachable if the browser has no usable random source (see
        // `order::id`). Refusing to review is the correct failure: submitting
        // without a usable idempotency key would give up the replay guarantee
        // silently, and a constant or guessable key would make core-api's
        // duplicate branch swallow a real, different order.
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

    Ok(ReviewedOrder {
        estimated_notional: match (qty, entry) {
            (Some(q), Some(e)) => Some(estimated_notional(q, e)),
            _ => None,
        },
        max_loss: match (geometry.as_ref(), qty) {
            (Some(g), Some(q)) => Some(max_loss(g.risk_per_unit, q)),
            _ => None,
        },
        geometry,
        asset_class: choice.asset_class,
        tif,
        request,
    })
}

/// One risk-engine violation, as echoed in a 422 body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Violation {
    /// One of the 11 `ViolationCode` slugs (`submit/reject.rs::code_str`), or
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
    /// 200 `{"duplicate": true}`: this exact request was already submitted and
    /// **no second order was placed**. A success. `prior_status` is the
    /// earlier submission's status and may itself be `rejected` or `failed`.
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
    /// 5xx. The order **may** still have reached the broker: `submit_order`
    /// marks the submission `failed` and returns 502 on *any* `place_order`
    /// error, including a timeout. Retry with the identical key.
    Failed { code: String },
    /// The server function itself could not reach core-api. Same posture as
    /// [`SubmitOutcome::Failed`]: the request may or may not have landed.
    Unreachable,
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
            SubmitOutcome::Failed { .. } | SubmitOutcome::Unreachable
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

/// The synchronous double-submit guard: read the phase and set it in one
/// uninterrupted step, returning the snapshot to send.
///
/// Call this as the **first statement** of the confirm handler, before any
/// `.await` or `spawn`. `None` means "do nothing" — either nothing is under
/// review, a submission is already in flight, or the settled outcome is not
/// one a same-key retry is valid for.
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

/// Record the outcome of the submission that is in flight.
///
/// A no-op unless the ticket is actually `Submitting`, so a late response that
/// arrives after the operator has moved on cannot resurrect an outcome panel
/// over a fresh draft.
pub fn settle(phase: &mut TicketPhase, outcome: SubmitOutcome) {
    if let TicketPhase::Submitting(reviewed) = phase {
        *phase = TicketPhase::Settled {
            reviewed: reviewed.clone(),
            outcome,
        };
    }
}

/// Return to editing, discarding the reviewed snapshot **and its key**. The
/// next review mints a fresh one.
pub fn back_to_edit(phase: &mut TicketPhase) {
    *phase = TicketPhase::Editing;
}

/// Turn a `POST /orders` status + body into one typed outcome. The only place
/// a core-api response body is parsed.
pub fn classify_place_response(status: u16, body: &str) -> SubmitOutcome {
    let json: serde_json::Value = serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
    let string_at = |key: &str| json.get(key).and_then(|v| v.as_str()).map(str::to_string);

    match status {
        202 => SubmitOutcome::Placed {
            // A 202 is an acceptance whether or not the body could be read.
            // Downgrading it to a failure would invite a retry the operator
            // does not need and put a lie on screen.
            client_order_id: string_at("client_order_id").unwrap_or_default(),
            broker_order_id: string_at("broker_order_id").unwrap_or_default(),
        },
        200 if json.get("duplicate").and_then(|v| v.as_bool()) == Some(true) => {
            SubmitOutcome::Duplicate {
                client_order_id: string_at("client_order_id").unwrap_or_default(),
                prior_status: string_at("status").unwrap_or_default(),
                broker_order_id: string_at("broker_order_id"),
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
        _ => SubmitOutcome::Refused {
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

    fn bracket_draft() -> OrderDraft {
        OrderDraft {
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            order_type: "limit".into(),
            bracket: true,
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
    fn a_reviewed_crypto_order_carries_and_reports_the_gtc_coercion() {
        // Spec finding I4, end to end through the review snapshot.
        let mut draft = bracket_draft();
        draft.instrument_id = "BTC-USD.X".into();
        draft.size = "0.001".into();
        draft.requested_tif = "day".into();
        let r = review(&draft, &instrument_choices()).expect("valid");
        assert_eq!(r.asset_class, AssetClass::Crypto);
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
        let mut phase = TicketPhase::Submitting(reviewed());
        settle(
            &mut phase,
            SubmitOutcome::Placed {
                client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
                broker_order_id: "b-1".into(),
            },
        );
        assert!(matches!(phase, TicketPhase::Settled { .. }));

        // A late response arriving after the operator left the phase must not
        // resurrect an outcome panel over a fresh draft.
        let mut editing = TicketPhase::Editing;
        settle(&mut editing, SubmitOutcome::Unreachable);
        assert!(matches!(editing, TicketPhase::Editing));
    }

    #[test]
    fn going_back_to_edit_discards_the_reviewed_snapshot_and_its_key() {
        let mut phase = TicketPhase::Reviewing(reviewed());
        back_to_edit(&mut phase);
        assert!(matches!(phase, TicketPhase::Editing));
    }

    #[test]
    fn a_202_is_placed() {
        let o = classify_place_response(
            202,
            r#"{"client_order_id":"capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427","broker_order_id":"b-1","status":"submitted"}"#,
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

    #[test]
    fn a_duplicate_preserves_the_prior_status_verbatim_including_a_bad_one() {
        // The duplicate body's `status` is the PRIOR submission's status, and
        // it can be "rejected" or "failed". The REQUEST succeeded (nothing was
        // double-placed) but the prior ORDER may not have, and the operator
        // has to be able to see which. broker_order_id is null when the prior
        // attempt never reached the broker.
        let o = classify_place_response(
            200,
            r#"{"client_order_id":"capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427","status":"rejected","broker_order_id":null,"duplicate":true}"#,
        );
        assert_eq!(
            o,
            SubmitOutcome::Duplicate {
                client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
                prior_status: "rejected".into(),
                broker_order_id: None,
            }
        );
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
            classify_place_response(401, ""),
            SubmitOutcome::SessionExpired
        );
        assert_eq!(classify_place_response(403, ""), SubmitOutcome::Forbidden);
        assert_eq!(classify_place_response(404, ""), SubmitOutcome::Unavailable);
        assert_eq!(
            classify_place_response(409, r#"{"error":"nothing closeable"}"#),
            SubmitOutcome::Refused {
                code: "conflict".into()
            }
        );
        assert_eq!(
            classify_place_response(400, r#"{"error":"map: no alpaca venue"}"#),
            SubmitOutcome::Refused {
                code: "bad_request".into()
            }
        );
    }

    #[test]
    fn a_5xx_is_failed_and_retryable_with_the_same_key() {
        // A 502 marks the submission failed server-side but the order MAY
        // have reached Alpaca. Same-key retry is the only safe response.
        let o = classify_place_response(502, r#"{"error":"place_order: timeout"}"#);
        assert_eq!(
            o,
            SubmitOutcome::Failed {
                code: "bad_gateway".into()
            }
        );
        assert!(o.is_same_id_retryable());
        assert!(classify_place_response(500, "").is_same_id_retryable());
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
            let rendered = format!("{:?}", classify_place_response(status, body));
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
        let o = classify_place_response(202, "not json at all");
        assert!(matches!(o, SubmitOutcome::Placed { .. }));
        assert!(o.is_success());
    }

    #[test]
    fn an_unparseable_422_still_reports_a_rejection_rather_than_nothing() {
        let o = classify_place_response(422, "not json at all");
        match o {
            SubmitOutcome::Rejected { violations, .. } => assert_eq!(violations.len(), 1),
            other => panic!("expected Rejected, got {other:?}"),
        }
    }
}
