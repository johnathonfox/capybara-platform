//! `GET /orders/working?strategy_id=<id>`: one strategy's OWN orders the broker
//! still holds open (#154).
//!
//! bot-runtime's interpreter used to see only broker positions. An entry that
//! had not filled yet looked exactly like a position closed elsewhere, so a
//! level-triggered signal entered again on every bar the order rested -- an
//! extended-session limit can rest for many. This read is what tells it an
//! entry is in flight.
//!
//! Two facts, each from where it is true:
//! - **Open** comes from the broker (`TradingClient::list_open_orders`), never
//!   from `oms_orders`: that projection is fed by the order stream, which is
//!   off on a disarmed host, and a stale "still open" would leave a strategy
//!   unable to enter again after its order was cancelled.
//! - **Own** comes from `order_submissions.strategy_id`, written at intent time
//!   before the vendor call (`db::write_ahead`), keyed by the `client_order_id`
//!   the broker echoes back. Bracket legs carry broker-minted ids that were
//!   never submitted by us, so they are not listed; another strategy's or a
//!   manual order never matches.
//!
//! The instrument is the registry id from `order_submissions`, not the broker
//! symbol, so no venue-symbol normalization happens here (crypto order symbols
//! differ between submission and the stream).
//!
//! One paced broker read. bot-runtime asks only when a bar's symbol holds no
//! position -- the only time the answer can change a decision.

use std::collections::HashMap;

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use sqlx::{PgPool, Row};

use super::alpaca::is_live_order_status;
use crate::submit::SubmitState;

/// Longest `strategy_id` accepted. Registry ids are short slugs; this only
/// bounds what is bound into the query.
const MAX_STRATEGY_ID_LEN: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkingOrderView {
    pub instrument_id: String,
    /// `"buy"` or `"sell"`, as the broker reports it.
    pub side: String,
    pub client_order_id: String,
    pub status: String,
}

/// The fields of one broker order this read needs. Anything else the broker
/// sends is ignored; an element missing one of these is skipped, not fatal.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct BrokerOpenOrder {
    pub client_order_id: String,
    pub side: String,
    pub status: String,
}

/// Parse the broker's open-order list, keeping only elements that are still
/// live and trade a side we understand. A malformed element is skipped and
/// counted rather than failing the batch -- the same per-element posture as
/// `cancel_scope::ids_to_cancel_for_symbol`.
pub(crate) fn parse_open_orders(raw: &[Box<RawValue>]) -> Vec<BrokerOpenOrder> {
    raw.iter()
        .filter_map(|element| match serde_json::from_str::<BrokerOpenOrder>(element.get()) {
            Ok(order) => Some(order),
            Err(err) => {
                tracing::warn!(error = %err, "working orders: unreadable broker order; skipping");
                metrics::counter!("working_orders_unreadable_total").increment(1);
                None
            }
        })
        .filter(|o| is_live_order_status(Some(o.status.as_str())))
        .filter(|o| matches!(o.side.as_str(), "buy" | "sell"))
        .filter(|o| !o.client_order_id.is_empty())
        .collect()
}

/// The broker's live orders that `attributed` (client_order_id -> instrument
/// id, for this strategy) says are ours. Broker order is preserved.
pub(crate) fn own_working_orders(
    open: Vec<BrokerOpenOrder>,
    attributed: &HashMap<String, String>,
) -> Vec<WorkingOrderView> {
    open.into_iter()
        .filter_map(|o| {
            let instrument_id = attributed.get(&o.client_order_id)?.clone();
            Some(WorkingOrderView {
                instrument_id,
                side: o.side,
                client_order_id: o.client_order_id,
                status: o.status,
            })
        })
        .collect()
}

/// Which of `client_order_ids` this strategy submitted, mapped to the
/// instrument each was submitted for.
pub async fn attributed_to_strategy(
    pool: &PgPool,
    strategy_id: &str,
    client_order_ids: &[String],
) -> Result<HashMap<String, String>, sqlx::Error> {
    if client_order_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = sqlx::query(
        "SELECT client_order_id, instrument_id FROM order_submissions \
         WHERE strategy_id = $1 AND client_order_id = ANY($2)",
    )
    .bind(strategy_id)
    .bind(client_order_ids)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            (
                r.get::<String, _>("client_order_id"),
                r.get::<String, _>("instrument_id"),
            )
        })
        .collect())
}

#[derive(Debug, Deserialize)]
pub struct WorkingOrdersQuery {
    pub strategy_id: String,
}

fn error(status: StatusCode, message: String) -> axum::response::Response {
    (status, Json(serde_json::json!({ "error": message }))).into_response()
}

pub async fn working_orders(
    State(st): State<SubmitState>,
    Query(q): Query<WorkingOrdersQuery>,
) -> axum::response::Response {
    let strategy_id = q.strategy_id.trim();
    if strategy_id.is_empty() || strategy_id.len() > MAX_STRATEGY_ID_LEN {
        return error(
            StatusCode::BAD_REQUEST,
            "strategy_id is required and must be a registry id".into(),
        );
    }
    let raw = match st.client.list_open_orders().await {
        Ok(raw) => raw,
        Err(e) => return error(StatusCode::BAD_GATEWAY, format!("list_open_orders: {e}")),
    };
    let open = parse_open_orders(&raw);
    let ids: Vec<String> = open.iter().map(|o| o.client_order_id.clone()).collect();
    match attributed_to_strategy(&st.pool, strategy_id, &ids).await {
        Ok(attributed) => {
            (StatusCode::OK, Json(own_working_orders(open, &attributed))).into_response()
        }
        Err(e) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("order attribution: {e}"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(json: &str) -> Box<RawValue> {
        RawValue::from_string(json.to_string()).unwrap()
    }

    #[test]
    fn keeps_live_orders_on_a_known_side_and_skips_the_rest() {
        let orders = vec![
            raw(r#"{"client_order_id":"capy-a","side":"buy","status":"new","symbol":"AAPL"}"#),
            raw(r#"{"client_order_id":"capy-b","side":"sell","status":"held"}"#),
            raw(r#"{"client_order_id":"capy-c","side":"buy","status":"filled"}"#),
            raw(r#"{"client_order_id":"capy-d","side":"sideways","status":"new"}"#),
            raw(r#"{"client_order_id":"","side":"buy","status":"new"}"#),
            raw(r#"{"side":"buy","status":"new"}"#),
        ];
        let open = parse_open_orders(&orders);
        let ids: Vec<&str> = open.iter().map(|o| o.client_order_id.as_str()).collect();
        assert_eq!(ids, vec!["capy-a", "capy-b"]);
    }

    #[test]
    fn only_orders_this_strategy_submitted_are_its_working_orders() {
        let open = vec![
            BrokerOpenOrder {
                client_order_id: "capy-mine".into(),
                side: "buy".into(),
                status: "accepted".into(),
            },
            // Another strategy's, a manual order, or a bracket leg the broker
            // minted: none of them is in this strategy's attribution.
            BrokerOpenOrder {
                client_order_id: "capy-theirs".into(),
                side: "buy".into(),
                status: "new".into(),
            },
        ];
        let attributed = HashMap::from([("capy-mine".to_string(), "BTC-USD.X".to_string())]);
        assert_eq!(
            own_working_orders(open, &attributed),
            vec![WorkingOrderView {
                instrument_id: "BTC-USD.X".into(),
                side: "buy".into(),
                client_order_id: "capy-mine".into(),
                status: "accepted".into(),
            }]
        );
    }
}
