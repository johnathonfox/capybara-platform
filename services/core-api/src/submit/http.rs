//! The order-intake HTTP surface: the write side of the one order path. Each
//! handler sources a MarketContext (inline Alpaca REST), runs the pure risk
//! engine, and only on Accept places the order (paced). Rejections are recorded
//! to the audit table AND fanned out on oms.rejections.v1. Auth is stubbed here
//! — slice F adds MFA/CSRF in front of these routes.

use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    routing::post,
    Json, Router,
};
use rust_decimal::Decimal;
use serde_json::json;

use bus::Producer;
use contracts::registry::{AssetClass, Registry};

use crate::risk::context::{MarketContext, RiskLimits};
use crate::risk::decision::Decision;
use crate::risk::request::OrderRequest;
use crate::risk::validate::evaluate;
use crate::submit::{alpaca::TradingClient, close, context, db, order, reject};

#[derive(Clone)]
pub struct SubmitState {
    pub pool: sqlx::PgPool,
    pub client: Arc<TradingClient>,
    pub producer: Arc<Producer>,
    pub registry: Arc<Registry>,
    pub limits: RiskLimits,
    pub max_quote_age_ns: i64,
}

pub fn router(state: SubmitState) -> Router {
    Router::new()
        .route("/orders", post(place))
        .route("/positions/{instrument_id}/close", post(close_position))
        .with_state(state)
}

async fn place(
    State(st): State<SubmitState>,
    Json(req): Json<OrderRequest>,
) -> axum::response::Response {
    submit_order(&st, req, None).await
}

async fn close_position(
    State(st): State<SubmitState>,
    Path(instrument_id): Path<String>,
) -> axum::response::Response {
    let ledger = match db::net_position(&st.pool, &instrument_id).await {
        Ok(n) => n,
        Err(e) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("net_position: {e}"),
            )
        }
    };
    let Some(inst) = st.registry.get(&instrument_id) else {
        return err(
            StatusCode::NOT_FOUND,
            format!("unknown instrument {instrument_id}"),
        );
    };
    let asset_class = inst.asset_class;
    let Some(alpaca_symbol) = inst.venues.get("alpaca").map(|v| v.symbol.clone()) else {
        return err(
            StatusCode::NOT_FOUND,
            format!("no alpaca venue for {instrument_id}"),
        );
    };
    let avail = match st.client.position_qty_available(&alpaca_symbol).await {
        Ok(a) => a,
        Err(e) => return err(StatusCode::BAD_GATEWAY, format!("position: {e}")),
    };
    let sell_qty = close::closeable_qty(ledger, avail);
    if sell_qty <= Decimal::ZERO {
        return err(StatusCode::CONFLICT, "nothing closeable".into());
    }
    let tif = if asset_class == AssetClass::Crypto {
        "gtc"
    } else {
        "day"
    };
    let close_req = OrderRequest {
        instrument_id: instrument_id.clone(),
        side: "sell".into(),
        order_type: "market".into(),
        qty: Some(sell_qty.to_string()),
        time_in_force: tif.into(),
        ..Default::default()
    };
    submit_order(&st, close_req, None).await
}

/// Shared place path: write-ahead → context → risk → submit.
async fn submit_order(
    st: &SubmitState,
    req: OrderRequest,
    supplied_id: Option<String>,
) -> axum::response::Response {
    let client_order_id = supplied_id.unwrap_or_else(order::new_client_order_id);

    match db::write_ahead(&st.pool, &client_order_id, &req).await {
        Ok(db::WriteAhead::Inserted) => {}
        Ok(db::WriteAhead::Duplicate(prior)) => {
            return (
                StatusCode::OK,
                Json(
                    json!({ "client_order_id": prior.client_order_id, "status": prior.status,
                             "broker_order_id": prior.broker_order_id, "duplicate": true }),
                ),
            )
                .into_response();
        }
        Err(e) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("write_ahead: {e}"),
            )
        }
    }

    let ctx = build_market_context(st, &req).await;
    let now_ns = common::time::now_unix_ns();

    match evaluate(&req, &ctx, &st.registry) {
        Decision::Accept => {}
        Decision::Reject(violations) => {
            let codes: Vec<&str> = violations
                .iter()
                .map(|v| reject::code_str(v.code))
                .collect();
            let messages = json!(violations
                .iter()
                .map(|v| v.message.clone())
                .collect::<Vec<_>>());
            if let Err(e) =
                db::record_rejection(&st.pool, &client_order_id, &req, &codes, &messages, now_ns)
                    .await
            {
                tracing::error!(error = %e, client_order_id = %client_order_id, "failed to persist rejection audit");
            }
            let ev = reject::build_rejection_event(&client_order_id, &req, &violations, now_ns);
            if let Err(e) = st.producer.send(&ev).await {
                tracing::warn!(error = %e, "failed to fan out rejection");
            }
            let _ = db::mark_status(&st.pool, &client_order_id, "rejected", 422).await;
            metrics::counter!("submit_rejections_total").increment(1);
            let body = json!({ "client_order_id": client_order_id, "status": "rejected",
                "violations": violations.iter().map(|v| json!({"code": reject::code_str(v.code), "message": v.message})).collect::<Vec<_>>() });
            return (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response();
        }
    }

    let mut body = match order::build_alpaca_order(&req, &st.registry) {
        Ok(b) => b,
        Err(e) => return err(StatusCode::BAD_REQUEST, format!("map: {e}")),
    };
    body.as_object_mut()
        .unwrap()
        .insert("client_order_id".into(), json!(client_order_id));

    match st.client.place_order(&body).await {
        Ok(placed) => {
            let _ =
                db::mark_submitted(&st.pool, &client_order_id, &placed.broker_order_id, 202).await;
            metrics::counter!("submit_orders_total").increment(1);
            (
                StatusCode::ACCEPTED,
                Json(json!({ "client_order_id": client_order_id, "broker_order_id": placed.broker_order_id, "status": "submitted" })),
            ).into_response()
        }
        Err(e) => {
            let _ = db::mark_status(&st.pool, &client_order_id, "failed", 502).await;
            metrics::counter!("submit_vendor_errors_total").increment(1);
            err(StatusCode::BAD_GATEWAY, format!("place_order: {e}"))
        }
    }
}

/// Build the MarketContext from inline REST. A quote-fetch error degrades to
/// no-quote (risk still enforces size caps); it must never block the order.
async fn build_market_context(st: &SubmitState, req: &OrderRequest) -> MarketContext {
    let inst = st.registry.get(&req.instrument_id);
    let asset_class = inst.map(|i| i.asset_class).unwrap_or(AssetClass::UsEquity);
    let alpaca_symbol = inst.and_then(|i| i.venues.get("alpaca").map(|v| v.symbol.clone()));

    let quote = match &alpaca_symbol {
        Some(sym) => match st.client.latest_quote(sym, asset_class).await {
            Ok(Some(body)) => context::parse_latest_quote(&body),
            Ok(None) => None,
            Err(e) => {
                tracing::warn!(error = %e, "latest_quote failed; degrading to no-quote");
                None
            }
        },
        None => None,
    };
    let clock_open = if asset_class == AssetClass::Crypto {
        Some(true)
    } else {
        st.client.clock_open().await.unwrap_or(None)
    };
    context::build_context(
        quote,
        asset_class,
        clock_open,
        common::time::now_unix_ns(),
        st.limits.clone(),
        st.max_quote_age_ns,
    )
}

fn err(code: StatusCode, msg: String) -> axum::response::Response {
    (code, Json(json!({ "error": msg }))).into_response()
}
