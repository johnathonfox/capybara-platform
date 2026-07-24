//! `GET /orders`: the read side of the OMS projection. Backs the MCP
//! `list_orders` tool. Pure row→view mapping (unit-tested) + the DB query
//! shell. Money stays decimal strings; enum smallints render to their stable
//! proto name (`Side::Buy` → "SIDE_BUY"), unknown ints fall back to the number.

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use contracts::proto::orders::{Origin, Side, Status};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::submit::SubmitState;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OrderView {
    pub order_id: String,
    pub broker_order_id: String,
    pub instrument_id: String,
    pub side: String,
    pub status: String,
    pub origin: String,
    pub qty: String,
    pub filled_qty: String,
    pub avg_fill_px: Option<String>,
    pub limit_px: Option<String>,
    pub reason: String,
    pub ts_ns: i64,
}

/// One `oms_orders` row's typed columns, decoupled from sqlx so the mapping is
/// unit-testable without a database.
pub struct OrderRow {
    pub order_id: String,
    pub broker_order_id: String,
    pub instrument_id: String,
    pub side: i16,
    pub status: i16,
    pub origin: i16,
    pub qty: Decimal,
    pub filled_qty: Decimal,
    pub avg_fill_px: Option<Decimal>,
    pub limit_px: Option<Decimal>,
    pub reason: String,
    pub ts_ns: i64,
}

fn side_name(v: i16) -> String {
    Side::try_from(v as i32)
        .map(|s| s.as_str_name().to_string())
        .unwrap_or_else(|_| v.to_string())
}
fn status_name(v: i16) -> String {
    Status::try_from(v as i32)
        .map(|s| s.as_str_name().to_string())
        .unwrap_or_else(|_| v.to_string())
}
fn origin_name(v: i16) -> String {
    Origin::try_from(v as i32)
        .map(|o| o.as_str_name().to_string())
        .unwrap_or_else(|_| v.to_string())
}

pub fn order_row_to_view(r: OrderRow) -> OrderView {
    OrderView {
        order_id: r.order_id,
        broker_order_id: r.broker_order_id,
        instrument_id: r.instrument_id,
        side: side_name(r.side),
        status: status_name(r.status),
        origin: origin_name(r.origin),
        qty: r.qty.to_string(),
        filled_qty: r.filled_qty.to_string(),
        avg_fill_px: r.avg_fill_px.map(|d| d.to_string()),
        limit_px: r.limit_px.map(|d| d.to_string()),
        reason: r.reason,
        ts_ns: r.ts_ns,
    }
}

#[derive(Debug, Deserialize)]
pub struct OrdersQuery {
    /// Optional case-insensitive proto status name (e.g. "filled", "accepted").
    pub status: Option<String>,
    /// Row cap; defaults to 100, hard-capped at 500 (no unbounded scans).
    pub limit: Option<i64>,
}

fn parse_status_filter(name: &str) -> Option<i16> {
    let upper = name.trim().to_uppercase();
    // Accept both "FILLED" and "STATUS_FILLED". Only `Status::Unspecified`'s
    // `as_str_name()` actually carries the `STATUS_` prefix (the rest are
    // bare, e.g. `Filled` -> "FILLED"), so both sides are compared with the
    // prefix stripped.
    let normalized = upper.strip_prefix("STATUS_").unwrap_or(&upper);
    (0..=64)
        .filter_map(|i| Status::try_from(i).ok())
        .find(|s| {
            let name = s.as_str_name();
            name.strip_prefix("STATUS_").unwrap_or(name) == normalized
        })
        .map(|s| s as i16)
}

/// Pool-only query shell, decoupled from the axum `State`/`SubmitState`
/// plumbing so it is directly exercisable in a postgres-gated integration
/// test without standing up a `TradingClient`/`Producer`/`Registry` (mirrors
/// `submit::db`'s pool-only functions, the repo's existing DB-IT convention).
pub async fn fetch_orders(
    pool: &PgPool,
    status_filter: Option<i16>,
    limit: i64,
) -> Result<Vec<OrderView>, sqlx::Error> {
    let rows = sqlx::query_as::<
        _,
        (
            String,
            String,
            String,
            i16,
            i16,
            i16,
            Decimal,
            Decimal,
            Option<Decimal>,
            Option<Decimal>,
            String,
            i64,
        ),
    >(
        "SELECT order_id, broker_order_id, instrument_id, side, status, origin, \
                qty, filled_qty, avg_fill_px, limit_px, reason, ts_ns \
         FROM oms_orders \
         WHERE ($1::smallint IS NULL OR status = $1) \
         ORDER BY updated_at DESC LIMIT $2",
    )
    .bind(status_filter)
    .bind(limit)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(
            |(
                order_id,
                broker_order_id,
                instrument_id,
                side,
                status,
                origin,
                qty,
                filled_qty,
                avg_fill_px,
                limit_px,
                reason,
                ts_ns,
            )| {
                order_row_to_view(OrderRow {
                    order_id,
                    broker_order_id,
                    instrument_id,
                    side,
                    status,
                    origin,
                    qty,
                    filled_qty,
                    avg_fill_px,
                    limit_px,
                    reason,
                    ts_ns,
                })
            },
        )
        .collect())
}

pub async fn list_orders(
    State(st): State<SubmitState>,
    Query(q): Query<OrdersQuery>,
) -> axum::response::Response {
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let status_filter = match q.status.as_deref() {
        Some(name) => match parse_status_filter(name) {
            Some(code) => Some(code),
            None => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": format!("unknown status filter: {name}") })),
                )
                    .into_response();
            }
        },
        None => None,
    };

    match fetch_orders(&st.pool, status_filter, limit).await {
        Ok(views) => (StatusCode::OK, Json(views)).into_response(),
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({ "error": format!("list_orders: {e}") })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_enums_to_names_and_money_to_strings() {
        let row = OrderRow {
            order_id: "o1".into(),
            broker_order_id: "b1".into(),
            instrument_id: "BTC-USD.X".into(),
            side: Side::Buy as i16,
            status: Status::Filled as i16,
            origin: Origin::Manual as i16,
            qty: Decimal::new(1, 3),                    // 0.001
            filled_qty: Decimal::new(1, 3),             // 0.001
            avg_fill_px: Some(Decimal::new(658062, 1)), // 65806.2
            limit_px: None,
            reason: String::new(),
            ts_ns: 42,
        };
        let v = order_row_to_view(row);
        assert_eq!(v.side, Side::Buy.as_str_name());
        assert_eq!(v.status, Status::Filled.as_str_name());
        assert_eq!(v.origin, Origin::Manual.as_str_name());
        assert_eq!(v.qty, "0.001");
        assert_eq!(v.avg_fill_px.as_deref(), Some("65806.2"));
        assert_eq!(v.limit_px, None);
    }

    #[test]
    fn unknown_enum_int_falls_back_to_number_not_dropped() {
        assert_eq!(side_name(99), "99");
    }

    #[test]
    fn parse_status_filter_accepts_bare_and_prefixed_names() {
        assert_eq!(parse_status_filter("filled"), Some(Status::Filled as i16));
        assert_eq!(
            parse_status_filter("STATUS_FILLED"),
            Some(Status::Filled as i16)
        );
        assert_eq!(parse_status_filter("not_a_status"), None);
    }
}
