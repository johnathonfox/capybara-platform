//! Pure classification of the `POST /positions/{id}/cancel-orders` response.
//!
//! **The rule this module exists for:** core-api answers **200 even when
//! `failed > 0`** (`core-api/src/submit/http.rs:205-213`) — a partial cancel is
//! not a server error, and the operator needs the counts. But for the operator
//! it *is* an error state: some orders are still resting on an instrument they
//! just tried to clear. So a 200 is not uniformly a success here, and
//! [`CancelOutcome::is_error`] is what the panel colours on —
//! `screens::trading::cancel_outcome` calls it directly and derives the
//! `Failed`-vs-not split from its answer rather than re-deciding it (finding
//! I3, whole-branch review: the two used to be hand-written twice and had
//! already drifted on [`CancelOutcome::Cancelled`]).
//!
//! **No server message ever escapes.** core-api's `err()` envelope
//! (`http.rs:512-514`) embeds internal state — connection strings, symbol
//! lookups, function names. Every variant here carries a fixed `code` this
//! module chose, never a string from the wire.

/// What a cancel-open-orders attempt did.
///
/// `Serialize`/`Deserialize` are required (not merely convenient): this type
/// is the return type of `api::cancel_orders_for_instrument`, a `#[server]`
/// fn, and dioxus-fullstack serializes the return value to cross the
/// server/client boundary — the same reason
/// `crate::order::state::SubmitOutcome` derives them.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CancelOutcome {
    /// Every resting order on the instrument was cancelled.
    Cancelled { canceled: u32, failed: u32 },
    /// 200, but the broker refused some cancels. **An error state** — orders
    /// are still resting.
    PartiallyFailed { canceled: u32, failed: u32 },
    /// 200 with nothing to do. Informational: a position with no protective
    /// legs is the normal case for a manually-opened one.
    NothingToCancel,
    /// 401.
    SessionExpired,
    /// 403 — a CSRF or role refusal.
    Forbidden,
    /// 404 — unknown instrument, no Alpaca venue, or trading disarmed on this
    /// deployment (spec finding I5 unmounts the whole router).
    Unavailable,
    /// Anything else, carried as a code this module chose.
    Failed { code: String },
    /// The server function could not reach core-api. The cancel may or may not
    /// have landed.
    Unreachable,
}

impl CancelOutcome {
    /// Whether this outcome demands operator attention. **A partial cancel is
    /// an error even though the wire said 200.**
    pub fn is_error(&self) -> bool {
        matches!(
            self,
            CancelOutcome::PartiallyFailed { .. }
                | CancelOutcome::SessionExpired
                | CancelOutcome::Forbidden
                | CancelOutcome::Unavailable
                | CancelOutcome::Failed { .. }
                | CancelOutcome::Unreachable
        )
    }
}

/// Map a status + body to a [`CancelOutcome`]. Pure; never logs.
pub fn classify_cancel_response(status: u16, body: &str) -> CancelOutcome {
    match status {
        200 => {
            let json: serde_json::Value = match serde_json::from_str(body) {
                Ok(v) => v,
                // We cannot prove anything was cancelled. Reporting success
                // would put a lie on screen beside a possibly-exposed position.
                Err(_) => {
                    return CancelOutcome::Failed {
                        code: "unreadable_response".into(),
                    }
                }
            };
            let num = |key: &str| json.get(key).and_then(serde_json::Value::as_u64);
            let (Some(canceled), Some(failed)) = (num("canceled"), num("failed")) else {
                return CancelOutcome::Failed {
                    code: "unreadable_response".into(),
                };
            };
            let canceled = canceled as u32;
            let failed = failed as u32;
            if failed > 0 {
                CancelOutcome::PartiallyFailed { canceled, failed }
            } else if canceled == 0 {
                CancelOutcome::NothingToCancel
            } else {
                CancelOutcome::Cancelled { canceled, failed }
            }
        }
        401 => CancelOutcome::SessionExpired,
        403 => CancelOutcome::Forbidden,
        404 => CancelOutcome::Unavailable,
        502 => CancelOutcome::Failed {
            code: "bad_gateway".into(),
        },
        s if (500..600).contains(&s) => CancelOutcome::Failed {
            code: "server_error".into(),
        },
        _ => CancelOutcome::Failed {
            code: "unexpected_status".into(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clean_cancel_reports_the_count() {
        let out = classify_cancel_response(
            200,
            r#"{"instrument_id":"AAPL.US","canceled":3,"failed":0}"#,
        );
        assert_eq!(
            out,
            CancelOutcome::Cancelled {
                canceled: 3,
                failed: 0
            }
        );
    }

    #[test]
    fn a_two_hundred_with_failures_is_an_error_state_not_a_success() {
        // The spec's explicit Branch 4 rule. core-api answers 200 because a
        // partial cancel is not a server error -- but for the operator it is an
        // error: some orders are still resting.
        let out = classify_cancel_response(
            200,
            r#"{"instrument_id":"AAPL.US","canceled":1,"failed":2}"#,
        );
        assert_eq!(
            out,
            CancelOutcome::PartiallyFailed {
                canceled: 1,
                failed: 2
            }
        );
        assert!(out.is_error(), "failed > 0 must read as an error");
    }

    #[test]
    fn nothing_to_cancel_is_informational_not_an_error() {
        // Zero resting orders is the normal case for a position with no
        // protective legs. Rendering it as a failure would train the operator
        // to ignore the colour.
        let out = classify_cancel_response(
            200,
            r#"{"instrument_id":"AAPL.US","canceled":0,"failed":0}"#,
        );
        assert_eq!(out, CancelOutcome::NothingToCancel);
        assert!(!out.is_error());
    }

    #[test]
    fn an_unreadable_two_hundred_body_is_an_error_never_a_silent_success() {
        // We cannot prove anything was cancelled. Claiming success here would
        // put a lie on screen next to a position that may still be exposed.
        let out = classify_cancel_response(200, "not json at all");
        assert!(out.is_error(), "an unreadable 200 must not read as success");
        assert_eq!(
            out,
            CancelOutcome::Failed {
                code: "unreadable_response".into()
            }
        );
    }

    #[test]
    fn status_codes_map_to_their_own_variants() {
        assert_eq!(
            classify_cancel_response(401, ""),
            CancelOutcome::SessionExpired
        );
        assert_eq!(classify_cancel_response(403, ""), CancelOutcome::Forbidden);
        assert_eq!(
            classify_cancel_response(404, r#"{"error":"unknown instrument X"}"#),
            CancelOutcome::Unavailable
        );
    }

    #[test]
    fn a_server_error_never_surfaces_the_servers_message() {
        // core-api's err() envelope embeds internal state -- "map: ...",
        // "list_open_orders_for_symbol: ...". None of it may reach a screen or
        // a log.
        let out = classify_cancel_response(
            502,
            r#"{"error":"list_open_orders_for_symbol: connection refused to 10.0.0.5:443"}"#,
        );
        assert_eq!(
            out,
            CancelOutcome::Failed {
                code: "bad_gateway".into()
            }
        );
        match out {
            CancelOutcome::Failed { code } => {
                assert!(!code.contains("10.0.0.5"), "no internal detail may escape");
                assert!(!code.contains("connection refused"));
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn the_serialized_shape_survives_the_server_to_wasm_boundary() {
        // Minor (Task 4, promoted at whole-branch review as M6): this type is
        // the return value of a `#[server]` fn, so dioxus-fullstack
        // serializes it on the server and deserializes it in wasm. Nothing
        // pinned the wire shape -- a variant or field rename compiles, passes
        // the whole workspace green, and breaks the two halves apart at
        // runtime only. The literal JSON is asserted, not just the round
        // trip, so a rename is a test failure rather than a silent re-pin.
        let cases = [
            (
                CancelOutcome::Cancelled {
                    canceled: 3,
                    failed: 0,
                },
                r#"{"Cancelled":{"canceled":3,"failed":0}}"#,
            ),
            (
                CancelOutcome::PartiallyFailed {
                    canceled: 1,
                    failed: 2,
                },
                r#"{"PartiallyFailed":{"canceled":1,"failed":2}}"#,
            ),
            (CancelOutcome::NothingToCancel, r#""NothingToCancel""#),
            (CancelOutcome::SessionExpired, r#""SessionExpired""#),
            (CancelOutcome::Forbidden, r#""Forbidden""#),
            (CancelOutcome::Unavailable, r#""Unavailable""#),
            (
                CancelOutcome::Failed {
                    code: "bad_gateway".into(),
                },
                r#"{"Failed":{"code":"bad_gateway"}}"#,
            ),
            (CancelOutcome::Unreachable, r#""Unreachable""#),
        ];
        for (value, expected_json) in cases {
            let json = serde_json::to_string(&value).expect("serialize");
            assert_eq!(json, expected_json, "wire shape changed for {value:?}");
            let back: CancelOutcome = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(back, value, "round trip lost information for {value:?}");
        }
    }

    #[test]
    fn an_unexpected_status_is_a_failure_rather_than_a_silent_success() {
        assert_eq!(
            classify_cancel_response(418, ""),
            CancelOutcome::Failed {
                code: "unexpected_status".into()
            }
        );
    }
}
