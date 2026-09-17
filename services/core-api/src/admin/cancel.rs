//! Cancel-all: broker-side order cancellation, direct (not on the order path —
//! a cancel creates no order, so principle #2 doesn't apply). `summarize` is
//! pure; `cancel_all` wraps the paced broker call, degrading any transport
//! failure to a single error entry rather than failing the response.

use axum::{
    extract::{Extension, State},
    response::Response,
};
use serde::Serialize;

use crate::auth::session::AuthedUser;
use crate::submit::alpaca::{CancelOutcome, TradingClient};

use super::flatten::ErrorItem;
use super::http::{self, AdminState, Summary};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CanceledItem {
    pub broker_order_id: String,
    pub status: String,
}

/// Fold broker cancel outcomes into the summary shape: 2xx → `canceled`,
/// anything else → a `cancel`-scoped error carrying the order id + status.
pub fn summarize(outcomes: Vec<CancelOutcome>) -> (Vec<CanceledItem>, Vec<ErrorItem>) {
    let mut canceled = Vec::new();
    let mut errors = Vec::new();
    for o in outcomes {
        if o.success {
            canceled.push(CanceledItem {
                broker_order_id: o.broker_order_id,
                status: "canceled".to_string(),
            });
        } else {
            errors.push(ErrorItem {
                scope: "cancel".to_string(),
                instrument_id: None,
                error: format!("order {}: status {}", o.broker_order_id, o.http_status),
            });
        }
    }
    (canceled, errors)
}

/// Cancel every open broker order. Best-effort: a transport/parse failure on
/// the DELETE call itself degrades to a single error entry, never propagates.
pub async fn cancel_all(client: &TradingClient) -> (Vec<CanceledItem>, Vec<ErrorItem>) {
    match client.cancel_all_orders().await {
        Ok(outcomes) => summarize(outcomes),
        Err(e) => (
            Vec::new(),
            vec![ErrorItem {
                scope: "cancel".to_string(),
                instrument_id: None,
                error: e.to_string(),
            }],
        ),
    }
}

/// Guarded against every other emergency sweep and detached from the request;
/// see `http::run_guarded_sweep`.
pub async fn handler(
    State(st): State<AdminState>,
    Extension(user): Extension<AuthedUser>,
    headers: axum::http::HeaderMap,
) -> Response {
    let actor = http::audit_actor(&user, &headers);
    http::run_guarded_sweep(st, "cancel_all", actor, |st| async move {
        let (canceled, errors) = cancel_all(&st.submit.client).await;
        Summary {
            canceled,
            flattened: Vec::new(),
            errors,
            // Cancel-all cancels protection on purpose and closes nothing, so
            // "unprotected" is not a partial-failure signal here — it is the
            // whole point of the button. Always empty; see `Summary`'s doc.
            unprotected: Vec::new(),
            ..Default::default()
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarize_splits_success_and_failure_outcomes() {
        let outcomes = vec![
            CancelOutcome {
                broker_order_id: "o1".into(),
                success: true,
                http_status: "200".into(),
            },
            CancelOutcome {
                broker_order_id: "o2".into(),
                success: false,
                http_status: "422".into(),
            },
        ];
        let (canceled, errors) = summarize(outcomes);
        assert_eq!(canceled.len(), 1);
        assert_eq!(canceled[0].broker_order_id, "o1");
        assert_eq!(canceled[0].status, "canceled");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].scope, "cancel");
        assert!(errors[0].error.contains("o2"));
        assert!(errors[0].error.contains("422"));
    }

    #[test]
    fn summarize_of_empty_outcomes_is_empty() {
        let (canceled, errors) = summarize(Vec::new());
        assert!(canceled.is_empty());
        assert!(errors.is_empty());
    }
}
