//! Flatten-all: enumerate every non-zero net position and route one emergency
//! close per instrument through D's existing submit path (write-ahead → risk
//! → paced Alpaca), exactly like a manual protective close except
//! `is_emergency = true` so the risk engine can't block the exit.
//!
//! **Side-aware emergency flatten.** A long position (positive net_qty) is
//! flattened with a market sell; a short position (negative net_qty) is
//! covered with a market buy of the full short size — see
//! `close::closeable_side_qty` (short-trading-design.md, slice 5).

use axum::{
    extract::{Extension, State},
    response::Response,
};
use contracts::registry::AssetClass;
use rust_decimal::Decimal;
use serde::Serialize;

use crate::auth::session::AuthedUser;
use crate::risk::request::OrderRequest;
use crate::submit::{close, db, SubmitState};

use super::http::{self, AdminState, Summary};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FlattenedItem {
    pub instrument_id: String,
    pub qty: String,
    pub status: String,
    pub broker_order_id: Option<String>,
}

/// One error entry in the admin summary — shared by cancel and flatten.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ErrorItem {
    pub scope: String,
    pub instrument_id: Option<String>,
    pub error: String,
}

/// Build the emergency close request: plain market order on `side`
/// (`"sell"` to flatten a long, `"buy"` to cover a short — see
/// `close::closeable_side_qty`), `is_emergency = true` so `evaluate` skips
/// marketability/freshness/size caps. Crypto forces GTC (DAY is rejected for
/// crypto — LESSONS); no I/O.
pub fn build_emergency_close(
    instrument_id: &str,
    side: &str,
    qty: Decimal,
    asset_class: AssetClass,
) -> OrderRequest {
    let tif = if asset_class == AssetClass::Crypto {
        "gtc"
    } else {
        "day"
    };
    OrderRequest {
        instrument_id: instrument_id.to_string(),
        side: side.to_string(),
        order_type: "market".to_string(),
        qty: Some(qty.to_string()),
        time_in_force: tif.to_string(),
        is_emergency: true,
        ..Default::default()
    }
}

/// Partition per-instrument outcomes into the summary shape.
pub fn fold(
    results: Vec<(String, Result<FlattenedItem, String>)>,
) -> (Vec<FlattenedItem>, Vec<ErrorItem>) {
    let mut flattened = Vec::new();
    let mut errors = Vec::new();
    for (instrument_id, outcome) in results {
        match outcome {
            Ok(item) => flattened.push(item),
            Err(error) => errors.push(ErrorItem {
                scope: "flatten".to_string(),
                instrument_id: Some(instrument_id),
                error,
            }),
        }
    }
    (flattened, errors)
}

/// Read D's submit path response into a flatten outcome: any 2xx is success
/// (extracting `broker_order_id` if present), anything else is a
/// per-instrument error carrying the status + body's `error` field.
async fn interpret_submit_response(
    resp: axum::response::Response,
) -> Result<Option<String>, String> {
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .map_err(|e| format!("reading submit response: {e}"))?;
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    if status.is_success() {
        return Ok(body
            .get("broker_order_id")
            .and_then(|v| v.as_str())
            .map(str::to_string));
    }
    let reason = body
        .get("error")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| body.to_string());
    Err(format!("submit rejected ({status}): {reason}"))
}

/// Close one instrument's net position: resolve the broker position symbol,
/// size side-aware (`close::closeable_side_qty` — long sells
/// `min(ledger, available)` fee-shave-clamped, short buys `abs(ledger)` to
/// cover), and route the emergency close through D's existing write-ahead →
/// risk → paced-Alpaca path.
pub(crate) async fn flatten_one(
    st: &SubmitState,
    instrument_id: &str,
    net_qty: Decimal,
) -> Result<FlattenedItem, String> {
    let Some(inst) = st.registry.instrument(instrument_id) else {
        return Err(format!("unknown instrument {instrument_id}"));
    };
    let asset_class = inst.asset_class;
    let Some(alpaca_venue) = inst.venues.get("alpaca") else {
        return Err(format!("no alpaca venue for {instrument_id}"));
    };
    let position_symbol = crate::submit::http::position_lookup_symbol(alpaca_venue);
    let avail = st
        .client
        .position_qty_available(&position_symbol)
        .await
        .map_err(|e| format!("position: {e}"))?;
    let Some((side, qty)) = close::closeable_side_qty(net_qty, avail) else {
        return Err("nothing closeable".to_string());
    };
    let close_req = build_emergency_close(instrument_id, side, qty, asset_class);
    let resp = crate::submit::http::submit_order(st, close_req, None).await;
    let broker_order_id = interpret_submit_response(resp).await?;
    Ok(FlattenedItem {
        instrument_id: instrument_id.to_string(),
        qty: qty.to_string(),
        status: "submitted".to_string(),
        broker_order_id,
    })
}

/// Enumerate every non-zero net position and close each. Idempotent by
/// construction: an already-flat book has no rows to enumerate, so a repeat
/// call submits nothing.
pub async fn flatten_all(st: &SubmitState) -> (Vec<FlattenedItem>, Vec<ErrorItem>) {
    let positions = match db::net_positions(&st.pool).await {
        Ok(p) => p,
        Err(e) => {
            return (
                Vec::new(),
                vec![ErrorItem {
                    scope: "flatten".to_string(),
                    instrument_id: None,
                    error: format!("net_positions: {e}"),
                }],
            )
        }
    };
    let mut results = Vec::with_capacity(positions.len());
    for (instrument_id, net_qty) in positions {
        // #79: the same per-instrument lock panic holds around its close, so
        // the protection sweep cannot place a stop across this read-and-close.
        let _instrument_lock =
            super::panic::emergency_instrument_lock(st, &instrument_id, "flatten_all").await;
        let outcome = flatten_one(st, &instrument_id, net_qty).await;
        results.push((instrument_id, outcome));
    }
    fold(results)
}

/// Guarded against every other emergency sweep and detached from the request;
/// see `http::run_guarded_sweep` for the double-cover it prevents.
pub async fn handler(
    State(st): State<AdminState>,
    Extension(user): Extension<AuthedUser>,
    headers: axum::http::HeaderMap,
) -> Response {
    let actor = http::audit_actor(&user, &headers);
    http::run_guarded_sweep(st, "flatten_all", actor, |st| async move {
        let (flattened, errors) = flatten_all(&st.submit).await;
        Summary {
            canceled: Vec::new(),
            flattened,
            errors,
            // Flatten-all cancels nothing, so a failed close here leaves
            // whatever protection was already resting exactly where it was.
            // Always empty; see `Summary`'s doc.
            unprotected: Vec::new(),
            ..Default::default()
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    #[test]
    fn crypto_close_uses_gtc_and_is_flagged_emergency() {
        let req = build_emergency_close("BTC-USD.X", "sell", d("0.5"), AssetClass::Crypto);
        assert_eq!(req.time_in_force, "gtc");
        assert_eq!(req.side, "sell");
        assert_eq!(req.order_type, "market");
        assert_eq!(req.qty, Some("0.5".to_string()));
        assert!(req.is_emergency);
    }

    #[test]
    fn equity_close_uses_day() {
        let req = build_emergency_close("AAPL.US", "sell", d("10"), AssetClass::UsEquity);
        assert_eq!(req.time_in_force, "day");
    }

    #[test]
    fn fold_partitions_successes_and_failures_preserving_order() {
        let results = vec![
            (
                "AAPL.US".to_string(),
                Ok(FlattenedItem {
                    instrument_id: "AAPL.US".into(),
                    qty: "10".into(),
                    status: "submitted".into(),
                    broker_order_id: Some("b1".into()),
                }),
            ),
            ("MSFT.US".to_string(), Err("nothing closeable".to_string())),
        ];
        let (flattened, errors) = fold(results);
        assert_eq!(flattened.len(), 1);
        assert_eq!(flattened[0].instrument_id, "AAPL.US");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].scope, "flatten");
        assert_eq!(errors[0].instrument_id.as_deref(), Some("MSFT.US"));
        assert_eq!(errors[0].error, "nothing closeable");
    }

    #[test]
    fn fold_of_empty_results_is_empty_summary() {
        let (flattened, errors) = fold(Vec::new());
        assert!(flattened.is_empty());
        assert!(errors.is_empty());
    }

    #[test]
    fn short_position_folds_as_a_flattened_buy_cover_not_an_error() {
        // A covered short is a success, not an error — the sign-branch below
        // (build_emergency_close / flatten_one) is what makes this true.
        let results = vec![(
            "BTC-USD.X".to_string(),
            Ok(FlattenedItem {
                instrument_id: "BTC-USD.X".into(),
                qty: "0.5".into(),
                status: "submitted".into(),
                broker_order_id: Some("b2".into()),
            }),
        )];
        let (flattened, errors) = fold(results);
        assert_eq!(flattened.len(), 1);
        assert_eq!(flattened[0].instrument_id, "BTC-USD.X");
        assert_eq!(errors.len(), 0);
    }

    #[test]
    fn build_emergency_close_short_covers_with_a_buy() {
        let req = build_emergency_close("AAPL.US", "buy", d("10"), AssetClass::UsEquity);
        assert_eq!(req.side, "buy");
        assert_eq!(req.qty, Some("10".to_string()));
        assert!(req.is_emergency);
    }

    #[test]
    fn build_emergency_close_long_sells_as_before() {
        let req = build_emergency_close("AAPL.US", "sell", d("10"), AssetClass::UsEquity);
        assert_eq!(req.side, "sell");
    }
}
