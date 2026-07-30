//! The `/admin/*` HTTP surface: emergency cancel-all / flatten-all / panic.
//! Mounted behind `require_auth` (session + CSRF) PLUS `require_admin` (role
//! check) — see `guard.rs`. Every call writes a best-effort audit row; a write
//! failure is logged, never fails the response (mirrors D's rejection audit).

use axum::{
    extract::{Extension, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use serde::Serialize;

use crate::auth::session::AuthedUser;
use crate::submit::SubmitState;

use super::{cancel, db, flatten, guard};

/// Shared state: the same `SubmitState` (pool + paced `Arc<TradingClient>` +
/// producer + registry + limits) the D submit routes use, so emergency closes
/// and cancels share the one broker client / RateGate.
#[derive(Clone)]
pub struct AdminState {
    pub submit: SubmitState,
}

/// The response envelope every `/admin/*` endpoint returns.
///
/// `/admin/orders/cancel-all` and `/admin/positions/flatten-all` answer `200`
/// even on partial failure, since the operator must see exactly what happened
/// rather than an opaque 500. Neither can strip protection it then fails to
/// replace: cancel-all leaving orders cancelled is precisely what was asked
/// for, and a failed flatten cancels nothing.
///
/// **`/admin/panic` is different** — it cancels each instrument's protective
/// bracket/OCO legs on the way to closing it, so a partial failure can leave a
/// real position with no stop. It uses [`panic_status`]: `200` when `errors` is
/// empty, `500` when it is not, **carrying this same full body either way**.
#[derive(Debug, Default, Serialize)]
pub struct Summary {
    pub canceled: Vec<cancel::CanceledItem>,
    pub flattened: Vec<flatten::FlattenedItem>,
    pub errors: Vec<flatten::ErrorItem>,
    /// Instrument ids whose close failed during a panic sweep, so protection
    /// may no longer be resting — positions that may be sitting with no
    /// broker-held stop right now (CLAUDE.md principle #6). Always present;
    /// `[]` when nothing is unprotected. The reason for each is in `errors`
    /// under the same `instrument_id`.
    ///
    /// Only `/admin/panic` ever populates this. The other two endpoints always
    /// report `[]`.
    pub unprotected: Vec<String>,
}

/// The status `/admin/panic` answers with: `200` on a clean sweep, `500` when
/// anything went wrong.
///
/// A 2xx here would be a lie a client cannot detect. `207 Multi-Status` was
/// considered and rejected for exactly that reason — it is a 2xx, so
/// `response.ok` is `true` and `StatusCode::is_success()` passes, which is the
/// failure mode this exists to remove. The detailed body is preserved in both
/// cases, so an operator loses nothing.
pub fn panic_status(summary: &Summary) -> StatusCode {
    if summary.errors.is_empty() {
        StatusCode::OK
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

pub fn router(state: AdminState) -> Router {
    Router::new()
        .route("/admin/orders/cancel-all", post(cancel::handler))
        .route("/admin/positions/flatten-all", post(flatten::handler))
        .route("/admin/panic", post(panic_handler))
        .layer(axum::middleware::from_fn(guard::require_admin))
        .with_state(state)
}

/// Cancel-all then flatten-all, in that order, merging both summaries.
async fn panic_handler(
    State(st): State<AdminState>,
    Extension(user): Extension<AuthedUser>,
) -> Response {
    let (canceled, mut errors) = cancel::cancel_all(&st.submit.client).await;
    let (flattened, flatten_errors) = flatten::flatten_all(&st.submit).await;
    errors.extend(flatten_errors);
    let summary = Summary {
        canceled,
        flattened,
        errors,
        // This handler still does the pre-fix account-wide cancel-then-flatten
        // sequence and cannot yet answer "which instrument did we strip
        // protection from and fail to close" -- that requires the
        // per-instrument sweep Task 3/4 wire in here. Left empty rather than
        // guessed at.
        unprotected: Vec::new(),
    };
    write_audit(&st, "panic", &user.username, &summary).await;
    (StatusCode::OK, Json(summary)).into_response()
}

/// Best-effort audit write: log-and-continue on failure, mirroring D's
/// rejection-audit handling (`submit::db::record_rejection`'s call sites).
pub(crate) async fn write_audit(st: &AdminState, action: &str, username: &str, summary: &Summary) {
    let result = serde_json::to_value(summary).unwrap_or(serde_json::Value::Null);
    let ts_ns = common::time::now_unix_ns();
    if let Err(e) = db::record_admin_action(&st.submit.pool, action, username, &result, ts_ns).await
    {
        tracing::error!(error = %e, action, username, "failed to persist admin_actions audit row");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::admin::flatten::ErrorItem;

    #[test]
    fn a_clean_summary_is_200() {
        assert_eq!(panic_status(&Summary::default()), StatusCode::OK);
    }

    #[test]
    fn a_summary_with_errors_is_500_not_200() {
        // The bug this fixes: a panic that cancelled every protective order and
        // then failed to close a position used to answer 200, so a client
        // checking response.ok saw success. The body still carries every
        // detail -- this is not the "opaque 500" the module doc rejects, it is
        // the same body with a status a client cannot misread.
        let summary = Summary {
            errors: vec![ErrorItem {
                scope: "flatten".to_string(),
                instrument_id: Some("AAPL.US".to_string()),
                error: "submit rejected (502)".to_string(),
            }],
            unprotected: vec!["AAPL.US".to_string()],
            ..Default::default()
        };
        assert_eq!(panic_status(&summary), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn a_summary_with_errors_but_no_unprotected_is_still_500() {
        // The previous test sets both `errors` and `unprotected`, so it can't
        // tell "500 iff errors non-empty" apart from "500 iff unprotected
        // non-empty". This case is reachable for real: an enumeration failure
        // (net_positions itself errors) produces exactly errors non-empty,
        // unprotected empty, because no instrument ids are known yet.
        let summary = Summary {
            errors: vec![ErrorItem {
                scope: "flatten".to_string(),
                instrument_id: None,
                error: "net_positions: connection closed".to_string(),
            }],
            unprotected: Vec::new(),
            ..Default::default()
        };
        assert_eq!(panic_status(&summary), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn unprotected_is_always_present_on_the_wire_even_when_empty() {
        // The UI reads this field unconditionally; an absent key would make
        // "no unprotected positions" and "this server does not report them"
        // the same thing.
        let v = serde_json::to_value(Summary::default()).unwrap();
        let obj = v.as_object().expect("an object");
        assert!(obj.contains_key("unprotected"), "{v}");
        assert_eq!(v["unprotected"], serde_json::json!([]));
    }

    #[test]
    fn unprotected_serializes_the_instrument_ids_verbatim() {
        let summary = Summary {
            unprotected: vec!["AAPL.US".to_string(), "BTC-USD.X".to_string()],
            ..Default::default()
        };
        let v = serde_json::to_value(&summary).unwrap();
        assert_eq!(
            v["unprotected"],
            serde_json::json!(["AAPL.US", "BTC-USD.X"])
        );
    }
}
