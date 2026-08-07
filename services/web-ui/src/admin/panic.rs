//! Pure wire types and classification for `POST /admin/panic`.
//!
//! **The one rule this module exists for:** the endpoint answers **200 when
//! `errors` is empty and 500 when it is not, carrying the SAME full body
//! either way** (`core-api/src/admin/http.rs::panic_status`). `207
//! Multi-Status` was considered and rejected there precisely because it is a
//! 2xx, so `response.ok` stays true. A client that treats the 500 as an opaque
//! failure therefore throws away the only report of which positions are now
//! sitting with no broker-held stop — which is the single most important thing
//! this endpoint produces.
//!
//! **An unreadable body is never a clean sweep.** We cannot prove nothing is
//! unprotected, and claiming otherwise is the most dangerous lie this screen
//! could tell.

use serde::{Deserialize, Serialize};

/// A broker order the sweep cancelled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanceledItem {
    pub broker_order_id: String,
    pub status: String,
}

/// A position the sweep submitted a close for. **`status` is the submission
/// status, not proof of a fill.**
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlattenedItem {
    pub instrument_id: String,
    pub qty: String,
    pub status: String,
    pub broker_order_id: Option<String>,
}

/// One failure. `scope` is `"cancel"`, `"flatten"`, `"flatten_shortfall"`,
/// `"panic_task"`, or `"broker_unreconciled"` — B5-BL8: the last was missing
/// from this list, which was written as though it were exhaustive and was
/// already wrong when it was written. Nothing breaks when a new scope appears
/// (the value is interpolated verbatim, never matched on), so treat this list
/// as *what core-api emits today* rather than a closed set.
/// `instrument_id` is absent whenever the failure is not
/// about one instrument's step — that is **not** only `"panic_task"`
/// (`core-api/src/admin/panic.rs::task_lost`, whose own outcome is unknown):
/// `enumeration_failure` in that same module also reports `instrument_id:
/// None`, under scope `"flatten"`, when the sweep never started because the
/// ledger could not be read. Callers must key off `instrument_id.is_none()`
/// itself, never assume it implies `scope == "panic_task"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorItem {
    pub scope: String,
    pub instrument_id: Option<String>,
    pub error: String,
}

/// The sweep's full report, identical in shape on 200 and 500.
///
/// **Deliberately no `#[serde(default)]` on any field here.** core-api's
/// `Summary` (`core-api/src/admin/http.rs:51-64`) always emits all four keys
/// — `unprotected` is documented as "always present; `[]` when nothing is
/// unprotected" — so nothing legitimate is lost by requiring them. Defaulting
/// a missing field would let `{}` or a shape-mismatched body deserialize into
/// a clean-looking [`PanicReport::default()`], which is exactly the "most
/// dangerous lie this screen could tell" this module's own doc rules out. A
/// shape mismatch must fail to parse and become
/// [`PanicOutcome::Unreadable`], not a silent clean sweep.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanicReport {
    pub canceled: Vec<CanceledItem>,
    pub flattened: Vec<FlattenedItem>,
    pub errors: Vec<ErrorItem>,
    /// Instrument ids whose stops were cancelled and whose close did not
    /// succeed — positions that may have **no broker-held stop right now**
    /// (CLAUDE.md #6). Always present; `[]` when clean. The reason for each is
    /// in `errors` under the same `instrument_id`.
    pub unprotected: Vec<String>,
    /// B5-BL9. A close that failed, which a **successful** broker read then
    /// confirmed the broker does not hold — ledger dust from a fee-shaved
    /// crypto round trip is the ordinary case. Shown so the refusal stays
    /// visible, but it is not an exposure.
    ///
    /// **`serde(default)` here, unlike the fields above, and the difference is
    /// deliberate.** Requiring those exists so a shape mismatch cannot
    /// deserialize into a clean-looking report. These two are safe to default
    /// because absent means *empty*, and empty is the CAUTIOUS reading: nothing
    /// is downgraded out of the alarm. Against an older core-api that does not
    /// send them, these ids arrive in `unprotected` as before — louder than
    /// necessary, never quieter.
    #[serde(default)]
    pub confirmed_flat: Vec<String>,
    /// B5-BL9. A close that failed, and whose confirming broker read ALSO
    /// failed. Genuinely unknown: not safe, not proven dangerous. See
    /// [`PanicReport::confirmed_flat`] for why this defaults.
    #[serde(default)]
    pub unconfirmed: Vec<String>,
}

impl PanicReport {
    /// Whether `unprotected` is non-empty — **and nothing more than that**.
    ///
    /// # This is not a safety signal. Do not lead a screen with it.
    ///
    /// B5-BL6. This doc used to say "this is what the screen leads with",
    /// which was both false and dangerous. `unprotected: []` does **not** mean
    /// "nothing is unprotected": core-api deliberately returns an empty
    /// `unprotected` alongside a non-empty `errors` for `task_lost` and
    /// `enumeration_failure`, where the honest reading is *"we do not know"*.
    /// Rendering a green all-clear from this predicate alone is exactly the
    /// Critical that shipped and was fixed in SP3 Branch 5.
    ///
    /// The screen leads with `screens::admin_panic::sweep_banner_state`, which
    /// is total over (`unprotected`, `errors`) and can only reach its `Clean`
    /// arm when **both** are empty. Any new consumer wanting "is this sweep
    /// safe?" must use that, not this.
    ///
    /// Kept rather than deleted because it names a real, narrow question
    /// ("did the sweep name anything unprotected?"). Its only current callers
    /// are its own tests.
    pub fn has_unprotected(&self) -> bool {
        !self.unprotected.is_empty()
    }
}

/// What a panic attempt did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PanicOutcome {
    /// The sweep ran and reported. **Covers both 200 and 500** — read
    /// `has_unprotected()` and `errors`, not the status.
    Swept(PanicReport),
    /// 409: a sweep was already running and **this request did nothing**.
    /// Informational. `message` is core-api's own written instruction to the
    /// operator (do not retry; check the broker) — surfaced verbatim on this
    /// admin-gated screen by deliberate exception; see `crate::admin`'s doc.
    AlreadyRunning { message: String },
    /// 401.
    SessionExpired,
    /// 403 — not an admin, or a CSRF refusal.
    Forbidden,
    /// 404 — trading disarmed on this deployment (`SUBMIT_ENABLED=false`
    /// unmounts the whole router).
    Unavailable,
    /// A response we could not parse. **Never** a clean sweep: the sweep may
    /// have cancelled protection it then failed to replace, and we cannot
    /// tell.
    Unreadable,
    /// The server function could not reach core-api. The sweep may or may not
    /// have run.
    Unreachable,
}

/// The fallback shown when a 409 body cannot be read. The status alone carries
/// the load-bearing fact.
const BUSY_FALLBACK: &str = "A panic sweep is already running. This request did \
                             nothing. Do not retry — check the broker directly to \
                             see what has been closed.";

/// Map a status + body to a [`PanicOutcome`]. Pure; never logs.
pub fn classify_panic_response(status: u16, body: &str) -> PanicOutcome {
    match status {
        200 | 500 => match serde_json::from_str::<PanicReport>(body) {
            Ok(report) => PanicOutcome::Swept(report),
            Err(_) => PanicOutcome::Unreadable,
        },
        409 => {
            let message = serde_json::from_str::<serde_json::Value>(body)
                .ok()
                .and_then(|v| {
                    v.get("error")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string)
                })
                .filter(|m| !m.trim().is_empty())
                .unwrap_or_else(|| BUSY_FALLBACK.to_string());
            PanicOutcome::AlreadyRunning { message }
        }
        401 => PanicOutcome::SessionExpired,
        403 => PanicOutcome::Forbidden,
        404 => PanicOutcome::Unavailable,
        _ => PanicOutcome::Unreadable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLEAN: &str = r#"{"canceled":[],"flattened":[{"instrument_id":"BTC-USD.X","qty":"0.001","status":"accepted","broker_order_id":"b1"}],"errors":[],"unprotected":[]}"#;

    const UNPROTECTED: &str = r#"{"canceled":[{"broker_order_id":"o1","status":"canceled"}],"flattened":[],"errors":[{"scope":"flatten","instrument_id":"BTC-USD.X","error":"place_order: 403 forbidden"}],"unprotected":["BTC-USD.X"]}"#;

    #[test]
    fn a_clean_sweep_reports_what_it_closed_and_nothing_unprotected() {
        let out = classify_panic_response(200, CLEAN);
        match out {
            PanicOutcome::Swept(r) => {
                assert!(r.unprotected.is_empty());
                assert_eq!(r.flattened.len(), 1);
                assert_eq!(r.flattened[0].qty, "0.001");
            }
            other => panic!("expected Swept, got {other:?}"),
        }
    }

    #[test]
    fn a_five_hundred_is_parsed_for_its_body_not_treated_as_opaque() {
        // The whole reason panic_status answers 500 rather than 207: a 2xx
        // would leave response.ok true. A screen that renders 500 as a generic
        // error throws away the only report of what is now unprotected.
        let out = classify_panic_response(500, UNPROTECTED);
        match out {
            PanicOutcome::Swept(r) => {
                assert_eq!(r.unprotected, vec!["BTC-USD.X".to_string()]);
                assert_eq!(r.errors.len(), 1);
                assert_eq!(r.errors[0].scope, "flatten");
            }
            other => panic!("a 500 must still be parsed: {other:?}"),
        }
    }

    #[test]
    fn a_report_knows_whether_anything_is_unprotected() {
        let clean = match classify_panic_response(200, CLEAN) {
            PanicOutcome::Swept(r) => r,
            o => panic!("{o:?}"),
        };
        let bad = match classify_panic_response(500, UNPROTECTED) {
            PanicOutcome::Swept(r) => r,
            o => panic!("{o:?}"),
        };
        assert!(!clean.has_unprotected());
        assert!(bad.has_unprotected());
    }

    #[test]
    fn a_four_oh_nine_is_informational_and_carries_the_servers_instruction() {
        // "this request did NOTHING" -- it must not read as a disaster, and
        // the server's message is a written instruction to the operator.
        let body = r#"{"code":"panic_in_progress","error":"a panic sweep has been running for 12s; this request did NOTHING."}"#;
        match classify_panic_response(409, body) {
            PanicOutcome::AlreadyRunning { message } => {
                assert!(message.contains("did NOTHING"), "{message}");
            }
            other => panic!("expected AlreadyRunning, got {other:?}"),
        }
    }

    #[test]
    fn a_four_oh_nine_with_an_unreadable_body_still_says_nothing_happened() {
        // The status alone carries the load-bearing fact.
        match classify_panic_response(409, "not json") {
            PanicOutcome::AlreadyRunning { message } => assert!(!message.is_empty()),
            other => panic!("expected AlreadyRunning, got {other:?}"),
        }
    }

    #[test]
    fn an_unreadable_success_body_is_never_reported_as_a_clean_sweep() {
        // We cannot prove nothing is unprotected. Claiming a clean sweep here
        // would be the single most dangerous lie this screen could tell.
        for status in [200u16, 500] {
            match classify_panic_response(status, "{{{ not json") {
                PanicOutcome::Unreadable => {}
                other => panic!("status {status} must be Unreadable, got {other:?}"),
            }
        }
    }

    #[test]
    fn auth_and_availability_statuses_get_their_own_variants() {
        assert!(matches!(
            classify_panic_response(401, ""),
            PanicOutcome::SessionExpired
        ));
        assert!(matches!(
            classify_panic_response(403, ""),
            PanicOutcome::Forbidden
        ));
        assert!(matches!(
            classify_panic_response(404, ""),
            PanicOutcome::Unavailable
        ));
    }

    #[test]
    fn every_error_entry_survives_classification() {
        // The spec requires EVERY entry to render. Truncating here would hide
        // an unprotected position's reason.
        let body = r#"{"canceled":[],"flattened":[],"errors":[
            {"scope":"cancel","instrument_id":"A.US","error":"e1"},
            {"scope":"flatten","instrument_id":"A.US","error":"e2"},
            {"scope":"flatten_shortfall","instrument_id":"B.US","error":"e3"},
            {"scope":"panic_task","instrument_id":null,"error":"e4"}
        ],"unprotected":["A.US","B.US"]}"#;
        match classify_panic_response(500, body) {
            PanicOutcome::Swept(r) => {
                assert_eq!(r.errors.len(), 4);
                assert_eq!(r.errors[3].instrument_id, None);
                assert_eq!(r.unprotected, vec!["A.US".to_string(), "B.US".to_string()]);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_well_formed_but_empty_object_is_unreadable_not_a_clean_sweep() {
        // `{}` parses as valid JSON, and if any PanicReport field defaulted on
        // a missing key this would deserialize into a spotless-looking
        // PanicReport::default() -- a clean sweep manufactured from a body
        // that said nothing at all. core-api always emits all four keys, so
        // a body missing them is a shape mismatch, not a legitimate omission,
        // and must classify as Unreadable on both statuses that carry a
        // PanicReport.
        for status in [200u16, 500] {
            match classify_panic_response(status, "{}") {
                PanicOutcome::Unreadable => {}
                other => panic!("status {status} must be Unreadable, got {other:?}"),
            }
        }
    }

    #[test]
    fn a_body_with_only_an_unrelated_key_is_unreadable_not_a_clean_sweep() {
        // Same failure mode as the empty object, reached a different way: a
        // syntactically valid body whose keys don't match PanicReport at all
        // (e.g. a proxy error envelope, or a renamed field) must not silently
        // resolve to an empty, "clean" report.
        for status in [200u16, 500] {
            match classify_panic_response(status, r#"{"unexpected_key":true}"#) {
                PanicOutcome::Unreadable => {}
                other => panic!("status {status} must be Unreadable, got {other:?}"),
            }
        }
    }

    #[test]
    fn dropping_only_the_unprotected_key_is_unreadable_not_a_silent_all_clear() {
        // The realistic version of the regression this module guards against:
        // NOT a body that says nothing at all (covered above), but one where
        // core-api renamed or dropped exactly the `unprotected` key while
        // every other key still deserializes fine. A `#[serde(default)]` on
        // `unprotected` alone would turn this into a silently "clean" report
        // -- the single most dangerous version of the lie, because the other
        // three fields look entirely normal and nothing else hints at the
        // gap.
        let body = r#"{"canceled":[],"flattened":[],"errors":[]}"#;
        for status in [200u16, 500] {
            match classify_panic_response(status, body) {
                PanicOutcome::Unreadable => {}
                other => panic!("status {status} must be Unreadable, got {other:?}"),
            }
        }
    }
}
