//! `GET /orders/rejections[?strategy_id=&limit=]`: the orders the risk engine
//! refused (gap #10).
//!
//! Every risk rejection already has a durable row: `submit_order` writes
//! `order_submissions` ahead of `evaluate`, and a `Reject` records
//! `order_rejections` under the same `client_order_id`. This route only reads
//! them back, newest first. Account-wide (CLAUDE.md #9): ticket, bots, MCP,
//! closes and flattens all pass through the same `submit_order`.
//!
//! An operator's Close outside the regular session with no reliable price
//! (`close_unpriced`) is here too since BACKLOG `F-34`: it writes its own
//! `order_rejections` row (no `order_submissions` row: nothing was
//! submitted), echoing the extended-hours limit close it could not price.
//!
//! Not every refusal is here, and the UI says so. Refusals answered before an
//! order is recorded write no row: a bot entry over the overnight-gap budget
//! (`overnight_gap_exceeds_daily_kill`) or queued for the next open
//! (`market_closed_for_entry`), the boundary 400s and 403s in
//! `submit::http`, and `bad_client_order_id`. A broker rejection lives in
//! `oms_orders`.
//!
//! Attribution is the request echo's own `strategy_id`/`strategy_version`
//! (written with every rejection), with `order_submissions` as the fallback
//! for a version on rows that predate its echo. It is caller-supplied
//! metadata, so the UI says "strategy", not "bot", and a bot's exits (sent
//! through `POST /positions/{id}/close`, which carries no strategy) list with
//! none. Money is the echo's own decimal strings, passed through verbatim.
//!
//! Pool-only and mounted beside the leaderboard, not on the submission arm:
//! the history of what was refused stays readable on a disarmed host.

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::get,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};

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
    /// `None`: no strategy on the order (ticket, MCP, a close or flatten,
    /// including a bot's exit).
    pub strategy_id: Option<String>,
    /// `None` with a `strategy_id`: the version was not recorded.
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

/// The page's columns. The strategy comes from the echo; the submission row
/// only fills a version the echo predates.
const SELECT_PAGE: &str = "SELECT r.id, r.client_order_id, r.instrument_id, r.codes, \
        r.messages, r.ts_ns, r.request->>'side' AS side, \
        r.request->>'order_type' AS order_type, r.request->>'qty' AS qty, \
        r.request->>'notional' AS notional, r.request->>'limit_price' AS limit_price, \
        r.request->>'stop_price' AS stop_price, r.request->>'strategy_id' AS strategy_id, \
        COALESCE((r.request->>'strategy_version')::int, s.strategy_version) \
            AS strategy_version \
     FROM order_rejections r \
     LEFT JOIN order_submissions s \
       ON s.client_order_id = r.client_order_id AND r.request->>'strategy_id' IS NOT NULL";

/// Pool-only query shell, exercisable in a Postgres-gated IT (the
/// `orders::fetch_orders` convention).
///
/// One statement per shape, never `($1 IS NULL OR ...)`: each must be able to
/// walk its index (the primary key, or `order_rejections_strategy_idx`)
/// newest first and stop at the limit. The count is its own statement, so
/// the page never materializes the whole history's JSON to learn its size.
pub async fn fetch_rejections(
    pool: &PgPool,
    strategy_id: Option<&str>,
    limit: i64,
) -> Result<RejectionList, sqlx::Error> {
    let (rows, total) = match strategy_id {
        None => {
            let rows = sqlx::query(&format!("{SELECT_PAGE} ORDER BY r.id DESC LIMIT $1"))
                .bind(limit)
                .fetch_all(pool)
                .await?;
            let total: i64 = sqlx::query_scalar("SELECT count(*) FROM order_rejections")
                .fetch_one(pool)
                .await?;
            (rows, total)
        }
        Some(id) => {
            let rows = sqlx::query(&format!(
                "{SELECT_PAGE} WHERE r.request->>'strategy_id' = $1 \
                 ORDER BY r.id DESC LIMIT $2"
            ))
            .bind(id)
            .bind(limit)
            .fetch_all(pool)
            .await?;
            let total: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM order_rejections WHERE request->>'strategy_id' = $1",
            )
            .bind(id)
            .fetch_one(pool)
            .await?;
            (rows, total)
        }
    };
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

/// Mounted on the protected surface beside the leaderboard (`main.rs`), so
/// it needs only the trading pool and survives a disarmed submission arm.
pub fn router(pool: PgPool) -> Router {
    Router::new()
        .route("/orders/rejections", get(list_rejections))
        .with_state(pool)
}

pub async fn list_rejections(
    State(pool): State<PgPool>,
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
    match fetch_rejections(&pool, strategy_id, limit).await {
        Ok(list) => (StatusCode::OK, Json(list)).into_response(),
        Err(e) => {
            // Logged here, never echoed: the body reaches bearer callers too.
            tracing::error!(error = %e, "list rejections failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "internal" })),
            )
                .into_response()
        }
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
