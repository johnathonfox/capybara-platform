//! `GET /orders`: the read side of the OMS projection. Backs the MCP
//! `list_orders` tool. Pure row→view mapping (unit-tested) + the DB query
//! shell. Money stays decimal strings; enum smallints render to their stable
//! proto name (`Side::Buy` → "BUY"), unknown ints fall back to the number.
//!
//! Each row carries its attribution (gap #13): the strategy, version and
//! trade idea recorded on its `order_submissions` row, found the way the OMS
//! itself finds it (`oms::db::load_submission`): the order's own row, else
//! the entry a `-prot-N` protective leg belongs to. Broker-minted ids (a
//! bracket's legs) and EXTERNAL orders carry none.
//!
//! Also here: the attempts placed from one trade idea
//! ([`fetch_idea_orders`]), read from `order_submissions`, so an attempt the
//! broker never saw (risk-refused, failed) still lists.

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use contracts::proto::orders::{Origin, Side, Status};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};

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
    /// The strategy that placed it, from its submission row. Caller-supplied
    /// metadata: attribution, not identity.
    pub strategy_id: Option<String>,
    /// Only with a `strategy_id`.
    pub strategy_version: Option<i32>,
    /// The trade idea it was loaded from (B8).
    pub idea_id: Option<String>,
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
    pub strategy_id: Option<String>,
    pub strategy_version: Option<i32>,
    pub idea_id: Option<String>,
}

pub(crate) fn side_name(v: i16) -> String {
    Side::try_from(v as i32)
        .map(|s| s.as_str_name().to_string())
        .unwrap_or_else(|_| v.to_string())
}
pub(crate) fn status_name(v: i16) -> String {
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
    // An EXTERNAL order was not placed by this platform, whatever a stray
    // submission row under a colliding id says.
    let external = r.origin == Origin::External as i16;
    let strategy_id = r.strategy_id.filter(|s| !external && !s.is_empty());
    let strategy_version = r.strategy_version.filter(|_| strategy_id.is_some());
    let idea_id = r.idea_id.filter(|s| !external && !s.is_empty());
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
        strategy_id,
        strategy_version,
        idea_id,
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
    // The page is limited FIRST, so the attribution lookup runs at most
    // `limit` times rather than once per row in the table. The lookup mirrors
    // `oms::db::load_submission`: the order's own row wins, else the entry a
    // `-prot-N` leg belongs to (greedy, so it splits at the LAST `-prot-`,
    // like `oms::state::protected_entry_id`).
    let rows = sqlx::query(
        "WITH page AS ( \
           SELECT order_id, broker_order_id, instrument_id, side, status, origin, \
                  qty, filled_qty, avg_fill_px, limit_px, reason, ts_ns, updated_at \
           FROM oms_orders \
           WHERE ($1::smallint IS NULL OR status = $1) \
           ORDER BY updated_at DESC LIMIT $2) \
         SELECT p.*, a.strategy_id, a.strategy_version, a.idea_id \
         FROM page p \
         LEFT JOIN LATERAL ( \
           SELECT s.strategy_id, s.strategy_version, s.idea_id \
           FROM order_submissions s \
           WHERE s.client_order_id = p.order_id \
              OR s.client_order_id = substring(p.order_id from '^(.+)-prot-[0-9]+$') \
           ORDER BY (s.client_order_id = p.order_id) DESC \
           LIMIT 1) a ON TRUE \
         ORDER BY p.updated_at DESC",
    )
    .bind(status_filter)
    .bind(limit)
    .fetch_all(pool)
    .await?;

    Ok(rows.iter().map(order_row_from).collect())
}

fn order_row_from(r: &sqlx::postgres::PgRow) -> OrderView {
    order_row_to_view(OrderRow {
        order_id: r.get::<String, _>("order_id"),
        broker_order_id: r.get::<String, _>("broker_order_id"),
        instrument_id: r.get::<String, _>("instrument_id"),
        side: r.get::<i16, _>("side"),
        status: r.get::<i16, _>("status"),
        origin: r.get::<i16, _>("origin"),
        qty: r.get::<Decimal, _>("qty"),
        filled_qty: r.get::<Decimal, _>("filled_qty"),
        avg_fill_px: r.get::<Option<Decimal>, _>("avg_fill_px"),
        limit_px: r.get::<Option<Decimal>, _>("limit_px"),
        reason: r.get::<String, _>("reason"),
        ts_ns: r.get::<i64, _>("ts_ns"),
        strategy_id: r.get::<Option<String>, _>("strategy_id"),
        strategy_version: r.get::<Option<i32>, _>("strategy_version"),
        idea_id: r.get::<Option<String>, _>("idea_id"),
    })
}

/// One attempt to place an order from a trade idea (gap #13), whether or not
/// the broker ever saw it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IdeaOrderAttempt {
    pub client_order_id: String,
    /// `pending` | `submitted` | `rejected` | `failed`, from
    /// `order_submissions.status`.
    pub submission_status: String,
    pub ts_submitted_ns: i64,
    pub side: String,
    pub instrument_id: String,
    /// The broker's view, once the order stream has reported it.
    pub order: Option<OrderView>,
    /// Post-fill protective stops placed for it (`-prot-N`), oldest first.
    /// A bracket's legs are broker-minted and not linked.
    pub protective_legs: Vec<OrderView>,
}

/// The newest `limit` attempts placed from `idea_id`, newest first.
///
/// Driven by `order_submissions_idea_idx`; the broker's row and the
/// protective legs are primary-key lookups, the legs' ids built with the
/// same rule that mints them (`protect::plan::protective_client_order_id`).
pub async fn fetch_idea_orders(
    pool: &PgPool,
    idea_id: &str,
    limit: i64,
) -> Result<Vec<IdeaOrderAttempt>, sqlx::Error> {
    let subs = sqlx::query(
        "SELECT client_order_id, status, ts_submitted, side, instrument_id, \
                protective_attempt, strategy_id, strategy_version, idea_id \
         FROM order_submissions WHERE idea_id = $1 \
         ORDER BY ts_submitted DESC, client_order_id DESC LIMIT $2",
    )
    .bind(idea_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;

    let mut ids: Vec<String> = Vec::new();
    for s in &subs {
        let coid: String = s.get("client_order_id");
        let attempts: i32 = s.get("protective_attempt");
        for n in 0..=attempts.max(0) {
            ids.push(crate::submit::protect::plan::protective_client_order_id(
                &coid, n,
            ));
        }
        ids.push(coid);
    }
    let orders = sqlx::query(
        "SELECT o.order_id, o.broker_order_id, o.instrument_id, o.side, o.status, \
                o.origin, o.qty, o.filled_qty, o.avg_fill_px, o.limit_px, o.reason, \
                o.ts_ns, s.strategy_id, s.strategy_version, s.idea_id \
         FROM oms_orders o \
         LEFT JOIN order_submissions s \
           ON s.client_order_id = COALESCE( \
                substring(o.order_id from '^(.+)-prot-[0-9]+$'), o.order_id) \
         WHERE o.order_id = ANY($1)",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await?;
    let mut by_id: std::collections::HashMap<String, OrderView> = orders
        .iter()
        .map(|r| (r.get::<String, _>("order_id"), order_row_from(r)))
        .collect();

    Ok(subs
        .iter()
        .map(|s| {
            let coid: String = s.get("client_order_id");
            let attempts: i32 = s.get("protective_attempt");
            let protective_legs = (0..=attempts.max(0))
                .filter_map(|n| {
                    by_id.remove(&crate::submit::protect::plan::protective_client_order_id(
                        &coid, n,
                    ))
                })
                .collect();
            IdeaOrderAttempt {
                order: by_id.remove(&coid),
                protective_legs,
                submission_status: s.get("status"),
                ts_submitted_ns: s.get("ts_submitted"),
                side: side_name(s.get::<i16, _>("side")),
                instrument_id: s.get("instrument_id"),
                client_order_id: coid,
            }
        })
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
            strategy_id: None,
            strategy_version: None,
            idea_id: None,
        };
        let v = order_row_to_view(row);
        assert_eq!(v.side, Side::Buy.as_str_name());
        assert_eq!(v.status, Status::Filled.as_str_name());
        assert_eq!(v.origin, Origin::Manual.as_str_name());
        assert_eq!(v.qty, "0.001");
        assert_eq!(v.avg_fill_px.as_deref(), Some("65806.2"));
        assert_eq!(v.limit_px, None);
    }

    fn attributed(origin: Origin, strategy: Option<&str>, version: Option<i32>) -> OrderRow {
        OrderRow {
            order_id: "capy-1".into(),
            broker_order_id: "b1".into(),
            instrument_id: "AAPL.US".into(),
            side: Side::Buy as i16,
            status: Status::Filled as i16,
            origin: origin as i16,
            qty: Decimal::ONE,
            filled_qty: Decimal::ONE,
            avg_fill_px: None,
            limit_px: None,
            reason: String::new(),
            ts_ns: 1,
            strategy_id: strategy.map(Into::into),
            strategy_version: version,
            idea_id: Some("idea_x".into()),
        }
    }

    #[test]
    fn a_bot_row_carries_its_strategy_and_version() {
        let v = order_row_to_view(attributed(Origin::Bot, Some("mom-1"), Some(3)));
        assert_eq!(v.strategy_id.as_deref(), Some("mom-1"));
        assert_eq!(v.strategy_version, Some(3));
        assert_eq!(v.idea_id.as_deref(), Some("idea_x"));
    }

    #[test]
    fn an_external_row_never_carries_attribution() {
        let v = order_row_to_view(attributed(Origin::External, Some("mom-1"), Some(3)));
        assert_eq!(
            (v.strategy_id, v.strategy_version, v.idea_id),
            (None, None, None)
        );
    }

    #[test]
    fn a_version_without_a_strategy_is_dropped_and_empty_is_none() {
        let v = order_row_to_view(attributed(Origin::Manual, None, Some(3)));
        assert_eq!(v.strategy_version, None);
        let v = order_row_to_view(attributed(Origin::Manual, Some(""), Some(3)));
        assert_eq!((v.strategy_id, v.strategy_version), (None, None));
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
