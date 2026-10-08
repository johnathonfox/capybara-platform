//! `GET /orders/rejections[?strategy_id=&limit=]`: the orders the risk engine
//! refused (gap #10).
//!
//! Every risk rejection already has a durable row: `submit_order` writes
//! `order_submissions` ahead of `evaluate`, and a `Reject` records
//! `order_rejections` under the same `client_order_id`. This route only reads
//! them back, newest first. Account-wide (CLAUDE.md #9): ticket, bots, MCP,
//! closes and flattens all pass through the same `submit_order`.
//!
//! Not every refusal is here, and the UI says so. A request refused for
//! malformed input before it is recorded (the boundary 400s in
//! `submit::http`, the `bad_client_order_id` 422) writes no row, and a broker
//! rejection lives in `oms_orders`, not here.
//!
//! Attribution prefers `order_submissions` (written at intent time, indexed
//! by `strategy_id`) and falls back to the request echo, so a rejection whose
//! submission row is gone still lists. Money is the echo's own decimal
//! strings, passed through verbatim and never parsed.

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};

use crate::submit::SubmitState;

/// Longest `strategy_id` accepted, the same bound as `GET /orders/working`.
const MAX_STRATEGY_ID_LEN: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ViolationView {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RejectionView {
    pub id: i64,
    pub client_order_id: String,
    pub instrument_id: String,
    pub side: Option<String>,
    pub order_type: Option<String>,
    pub qty: Option<String>,
    pub notional: Option<String>,
    pub limit_price: Option<String>,
    pub stop_price: Option<String>,
    /// `None` is a manual order (ticket, MCP, close, flatten).
    pub strategy_id: Option<String>,
    /// `None` with a `strategy_id` is a bot order whose version was not
    /// recorded.
    pub strategy_version: Option<i32>,
    /// Same shape as the 422 body the caller got.
    pub violations: Vec<ViolationView>,
    /// When risk evaluated the order, unix ns.
    pub ts_ns: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RejectionList {
    /// Every row matching the filter, not only this page.
    pub total: i64,
    pub rejections: Vec<RejectionView>,
}

/// One row's columns, decoupled from sqlx so the mapping is unit-testable.
pub struct RejectionRow {
    pub id: i64,
    pub client_order_id: String,
    pub instrument_id: String,
    pub side: Option<String>,
    pub order_type: Option<String>,
    pub qty: Option<String>,
    pub notional: Option<String>,
    pub limit_price: Option<String>,
    pub stop_price: Option<String>,
    pub strategy_id: Option<String>,
    pub strategy_version: Option<i32>,
    pub codes: Vec<String>,
    pub messages: serde_json::Value,
    pub ts_ns: i64,
}

/// Pair `codes[i]` with `messages[i]`. Both were built from the same
/// violation list in the same order. A code is never dropped: a missing or
/// non-string message, or a `messages` that is not an array, becomes "".
pub fn rejection_row_to_view(r: RejectionRow) -> RejectionView {
    let messages = r.messages.as_array();
    let violations = r
        .codes
        .into_iter()
        .enumerate()
        .map(|(i, code)| ViolationView {
            code,
            message: messages
                .and_then(|m| m.get(i))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
        })
        .collect();
    RejectionView {
        id: r.id,
        client_order_id: r.client_order_id,
        instrument_id: r.instrument_id,
        side: r.side,
        order_type: r.order_type,
        qty: r.qty,
        notional: r.notional,
        limit_price: r.limit_price,
        stop_price: r.stop_price,
        strategy_id: r.strategy_id,
        strategy_version: r.strategy_version,
        violations,
        ts_ns: r.ts_ns,
    }
}

#[derive(Debug, Deserialize)]
pub struct RejectionsQuery {
    pub strategy_id: Option<String>,
    /// Row cap; defaults to 100, clamped to 1..=500 like `GET /orders`.
    pub limit: Option<i64>,
}

/// `Ok(None)` for no filter, `Ok(Some(id))` for a usable one, `Err` for a
/// present but unusable one (empty after trim, or too long to be a registry
/// id).
pub fn strategy_filter(raw: Option<&str>) -> Result<Option<&str>, &'static str> {
    match raw.map(str::trim) {
        None => Ok(None),
        Some(id) if id.is_empty() || id.len() > MAX_STRATEGY_ID_LEN => {
            Err("strategy_id must be a registry id")
        }
        Some(id) => Ok(Some(id)),
    }
}

/// Pool-only query shell, exercisable in a Postgres-gated IT without a
/// `SubmitState` (the `orders::fetch_orders` convention). `COUNT(*) OVER ()`
/// is computed before `LIMIT`, so `total` is exact and from the same
/// snapshot as the page.
pub async fn fetch_rejections(
    pool: &PgPool,
    strategy_id: Option<&str>,
    limit: i64,
) -> Result<RejectionList, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT r.id, r.client_order_id, r.instrument_id, r.codes, r.messages, r.ts_ns, \
                r.request->>'side' AS side, r.request->>'order_type' AS order_type, \
                r.request->>'qty' AS qty, r.request->>'notional' AS notional, \
                r.request->>'limit_price' AS limit_price, \
                r.request->>'stop_price' AS stop_price, \
                COALESCE(s.strategy_id, r.request->>'strategy_id') AS strategy_id, \
                COALESCE(s.strategy_version, (r.request->>'strategy_version')::int) \
                    AS strategy_version, \
                COUNT(*) OVER () AS total \
         FROM order_rejections r \
         LEFT JOIN order_submissions s ON s.client_order_id = r.client_order_id \
         WHERE ($1::text IS NULL OR COALESCE(s.strategy_id, r.request->>'strategy_id') = $1) \
         ORDER BY r.id DESC LIMIT $2",
    )
    .bind(strategy_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;

    let total = rows.first().map(|r| r.get::<i64, _>("total")).unwrap_or(0);
    let rejections = rows
        .into_iter()
        .map(|r| {
            rejection_row_to_view(RejectionRow {
                id: r.get("id"),
                client_order_id: r.get("client_order_id"),
                instrument_id: r.get("instrument_id"),
                side: r.get("side"),
                order_type: r.get("order_type"),
                qty: r.get("qty"),
                notional: r.get("notional"),
                limit_price: r.get("limit_price"),
                stop_price: r.get("stop_price"),
                strategy_id: r.get("strategy_id"),
                strategy_version: r.get("strategy_version"),
                codes: r.get("codes"),
                messages: r.get("messages"),
                ts_ns: r.get("ts_ns"),
            })
        })
        .collect();
    Ok(RejectionList { total, rejections })
}

pub async fn list_rejections(
    State(st): State<SubmitState>,
    Query(q): Query<RejectionsQuery>,
) -> axum::response::Response {
    let strategy_id = match strategy_filter(q.strategy_id.as_deref()) {
        Ok(id) => id,
        Err(msg) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": msg })),
            )
                .into_response()
        }
    };
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    match fetch_rejections(&st.pool, strategy_id, limit).await {
        Ok(list) => (StatusCode::OK, Json(list)).into_response(),
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({ "error": format!("list_rejections: {e}") })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(codes: &[&str], messages: serde_json::Value) -> RejectionRow {
        RejectionRow {
            id: 7,
            client_order_id: "capy-1".into(),
            instrument_id: "BTC-USD.X".into(),
            side: Some("buy".into()),
            order_type: Some("limit".into()),
            qty: Some("0.00010000".into()),
            notional: None,
            limit_price: Some("65000.10".into()),
            stop_price: None,
            strategy_id: None,
            strategy_version: None,
            codes: codes.iter().map(|c| c.to_string()).collect(),
            messages,
            ts_ns: 42,
        }
    }

    #[test]
    fn codes_pair_with_messages_by_index() {
        let v = rejection_row_to_view(row(
            &["max_notional", "stale_quote"],
            serde_json::json!(["too big", "quote is 9s old"]),
        ));
        assert_eq!(
            v.violations,
            [
                ViolationView {
                    code: "max_notional".into(),
                    message: "too big".into()
                },
                ViolationView {
                    code: "stale_quote".into(),
                    message: "quote is 9s old".into()
                },
            ]
        );
    }

    #[test]
    fn a_code_is_never_dropped_for_a_missing_or_malformed_message() {
        let v = rejection_row_to_view(row(&["a", "b"], serde_json::json!(["only one"])));
        assert_eq!(v.violations.len(), 2);
        assert_eq!(v.violations[1].message, "");
        let v = rejection_row_to_view(row(&["a"], serde_json::json!({"not": "an array"})));
        assert_eq!(v.violations[0].code, "a");
        assert_eq!(v.violations[0].message, "");
        let v = rejection_row_to_view(row(&["a"], serde_json::json!([17])));
        assert_eq!(v.violations[0].message, "");
    }

    #[test]
    fn money_passes_through_verbatim_and_manual_is_null() {
        let v = rejection_row_to_view(row(&["x"], serde_json::json!(["m"])));
        assert_eq!(v.qty.as_deref(), Some("0.00010000"));
        assert_eq!(v.limit_price.as_deref(), Some("65000.10"));
        let json = serde_json::to_value(&v).unwrap();
        assert!(json["strategy_id"].is_null());
        assert!(json["strategy_version"].is_null());
        assert!(json["notional"].is_null());
    }

    #[test]
    fn the_strategy_filter_rejects_what_cannot_be_a_registry_id() {
        assert_eq!(strategy_filter(None), Ok(None));
        assert_eq!(strategy_filter(Some("mom-1")), Ok(Some("mom-1")));
        assert_eq!(strategy_filter(Some("  mom-1 ")), Ok(Some("mom-1")));
        assert!(strategy_filter(Some("   ")).is_err());
        assert!(strategy_filter(Some(&"x".repeat(129))).is_err());
        assert!(strategy_filter(Some(&"x".repeat(128))).is_ok());
    }
}
