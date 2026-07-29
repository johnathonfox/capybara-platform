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
    routing::{get, post},
    Json, Router,
};
use rust_decimal::Decimal;
use serde_json::json;
use std::str::FromStr;

use bus::Producer;
use contracts::registry::{AssetClass, Registry};

use crate::risk::context::{MarketContext, RiskLimits};
use crate::risk::decision::Decision;
use crate::risk::request::OrderRequest;
use crate::risk::shortability::ShortabilityCache;
use crate::risk::validate::evaluate;
use crate::submit::{alpaca::TradingClient, client_id, close, context, db, order, reject};

#[derive(Clone)]
pub struct SubmitState {
    pub pool: sqlx::PgPool,
    pub client: Arc<TradingClient>,
    pub producer: Arc<Producer>,
    pub registry: Arc<Registry>,
    pub limits: RiskLimits,
    pub max_quote_age_ns: i64,
    /// Short-TTL cache of per-asset broker `shortable` flags, feeding the
    /// pre-trade shortability gate (short-trading-design.md, slice 4).
    pub shortability: Arc<ShortabilityCache>,
}

pub fn router(state: SubmitState) -> Router {
    Router::new()
        .route(
            "/orders",
            post(place).get(crate::submit::orders::list_orders),
        )
        .route("/positions/{instrument_id}/close", post(close_position))
        .route(
            "/positions/{instrument_id}/cancel-orders",
            post(cancel_orders_for_instrument),
        )
        .route("/positions", get(positions))
        .route("/positions/ledger", get(ledger_positions))
        .route("/account/equity", get(account_equity))
        .route("/account/portfolio-history", get(portfolio_history))
        .with_state(state)
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct PositionView {
    pub instrument_id: String,
    pub qty: String,
    pub avg_price: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct EquityView {
    pub equity: String,
    pub last_equity: String,
}

/// One instrument's net position **as the Postgres ledger computes it** —
/// `Σ filled buys − Σ filled sells` over `oms_orders`
/// (`submit::db::net_position`).
///
/// This is the number `POST /positions/{instrument_id}/close` actually acts
/// on (`close_position` below reads exactly that function), which is why it
/// is exposed separately from `GET /positions` (broker truth) and from the
/// gateway's Redis running net. All three can disagree — spec finding I3 —
/// and a UI that renders a Close affordance must show the operator the
/// number the server will use, not whichever one it happened to have.
///
/// Broker `qty_available` also participates in capping the close size
/// (`close::closeable_side_qty`), but it is not this number.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct LedgerPositionView {
    pub instrument_id: String,
    pub net_qty: String,
}

/// Render `db::net_positions`' rows to the wire view. `net_qty` is the
/// `Decimal`'s own string form — scale preserved, never rounded, never a
/// float (CLAUDE.md principle #4).
pub(crate) fn map_ledger_positions(rows: Vec<(String, Decimal)>) -> Vec<LedgerPositionView> {
    rows.into_iter()
        .map(|(instrument_id, net)| LedgerPositionView {
            instrument_id,
            net_qty: net.to_string(),
        })
        .collect()
}

/// Map broker-truth positions to the wire view, resolving each Alpaca symbol
/// to its canonical instrument id and re-validating qty/avg_price are real
/// decimals (LESSONS: parse to decimals at the boundary). An unmapped symbol
/// or a non-decimal field is skipped (logged + metered), never fails the
/// whole batch — the same resilient-per-element posture as
/// `alpaca::parse_cancel_all`.
pub(crate) fn map_positions(
    raw: Vec<crate::submit::alpaca::BrokerPosition>,
    registry: &Registry,
) -> Vec<PositionView> {
    raw.into_iter()
        .filter_map(|p| {
            let Some(instrument_id) = registry.resolve("alpaca", &p.symbol) else {
                tracing::warn!(symbol = %p.symbol, "list_positions: unmapped alpaca symbol; skipping");
                metrics::counter!("bot_positions_unmapped_total").increment(1);
                return None;
            };
            let qty = Decimal::from_str(&p.qty).ok()?;
            let avg_price = Decimal::from_str(&p.avg_entry_price).ok()?;
            Some(PositionView {
                instrument_id: instrument_id.to_string(),
                qty: qty.to_string(),
                avg_price: avg_price.to_string(),
            })
        })
        .collect()
}

/// Validate + normalize the account snapshot's decimal fields. `None` on a
/// non-decimal field (vendor garbage) — the caller degrades to a 502, never
/// a silently-wrong equity number.
pub(crate) fn map_equity(acct: crate::submit::alpaca::BrokerAccount) -> Option<EquityView> {
    let equity = Decimal::from_str(&acct.equity).ok()?;
    let last_equity = Decimal::from_str(&acct.last_equity).ok()?;
    Some(EquityView {
        equity: equity.to_string(),
        last_equity: last_equity.to_string(),
    })
}

async fn positions(State(st): State<SubmitState>) -> axum::response::Response {
    match st.client.list_positions().await {
        Ok(raw) => (StatusCode::OK, Json(map_positions(raw, &st.registry))).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, format!("list_positions: {e}")),
    }
}

/// `GET /positions/ledger` — read-only. Every instrument with a non-zero net
/// filled position in the OMS ledger.
///
/// `db::net_positions` already excludes zero nets in SQL (`HAVING ... <> 0`),
/// so a flat book returns `[]`, not a list of zeros. Additive: a new route
/// over a function the admin flatten-all sweep already uses. No migration.
async fn ledger_positions(State(st): State<SubmitState>) -> axum::response::Response {
    match db::net_positions(&st.pool).await {
        Ok(rows) => (StatusCode::OK, Json(map_ledger_positions(rows))).into_response(),
        Err(e) => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("net_positions: {e}"),
        ),
    }
}

async fn account_equity(State(st): State<SubmitState>) -> axum::response::Response {
    match st.client.get_account().await {
        Ok(acct) => match map_equity(acct) {
            Some(view) => (StatusCode::OK, Json(view)).into_response(),
            None => err(
                StatusCode::BAD_GATEWAY,
                "get_account: non-decimal equity fields".into(),
            ),
        },
        Err(e) => err(StatusCode::BAD_GATEWAY, format!("get_account: {e}")),
    }
}

/// `GET /account/portfolio-history?period=&timeframe=` — proxies Alpaca's
/// `GET /v2/account/portfolio/history` verbatim. Display-only chart telemetry;
/// the vendor JSON is passed through as-is rather than parsed into decimals
/// (money is never a float, and this is never an execution input).
#[derive(Debug, serde::Deserialize)]
struct PortfolioHistoryQuery {
    period: Option<String>,
    timeframe: Option<String>,
}

async fn portfolio_history(
    State(st): State<SubmitState>,
    axum::extract::Query(q): axum::extract::Query<PortfolioHistoryQuery>,
) -> axum::response::Response {
    match st
        .client
        .get_portfolio_history(q.period.as_deref(), q.timeframe.as_deref())
        .await
    {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, format!("portfolio_history: {e}")),
    }
}

/// Filter raw `GET /v2/orders` objects to just the ids belonging to
/// `target_symbol` — re-validates the vendor's own query-level symbol filter
/// rather than trusting it alone (vendor JSON is untrusted intermediate
/// data). A malformed element is skipped, never fails the batch.
#[derive(serde::Deserialize)]
struct OpenOrderRef {
    #[serde(default)]
    id: String,
    #[serde(default)]
    symbol: String,
}

pub(crate) fn ids_to_cancel_for_symbol(
    raw_orders: &[Box<serde_json::value::RawValue>],
    target_symbol: &str,
) -> Vec<String> {
    raw_orders
        .iter()
        .filter_map(|raw| serde_json::from_str::<OpenOrderRef>(raw.get()).ok())
        .filter(|o| o.symbol == target_symbol && !o.id.is_empty())
        .map(|o| o.id)
        .collect()
}

/// Symbol-scoped cancel: `POST /positions/{instrument_id}/cancel-orders`
/// touches ONLY that one instrument's resting orders — see this task's design
/// note on why the account-wide `cancel_all_orders` must never be used here.
async fn cancel_orders_for_instrument(
    State(st): State<SubmitState>,
    Path(instrument_id): Path<String>,
) -> axum::response::Response {
    let Some(inst) = st.registry.get(&instrument_id) else {
        return err(
            StatusCode::NOT_FOUND,
            format!("unknown instrument {instrument_id}"),
        );
    };
    let Some(alpaca_venue) = inst.venues.get("alpaca") else {
        return err(
            StatusCode::NOT_FOUND,
            format!("no alpaca venue for {instrument_id}"),
        );
    };
    // The slashed submission-time symbol (matches `order.rs::build_alpaca_order`),
    // NOT the slashless `order_stream_symbol` used for position lookups.
    let symbol = alpaca_venue.symbol.clone();

    let raw_orders = match st.client.list_open_orders_for_symbol(&symbol).await {
        Ok(o) => o,
        Err(e) => {
            return err(
                StatusCode::BAD_GATEWAY,
                format!("list_open_orders_for_symbol: {e}"),
            )
        }
    };
    let ids = ids_to_cancel_for_symbol(&raw_orders, &symbol);

    let mut canceled = 0usize;
    let mut failed = 0usize;
    for id in &ids {
        match st.client.cancel_order_by_id(id).await {
            Ok(()) => canceled += 1,
            Err(e) => {
                tracing::warn!(error = %e, broker_order_id = %id, instrument_id, "cancel_order_by_id failed");
                failed += 1;
            }
        }
    }
    (
        StatusCode::OK,
        Json(json!({ "instrument_id": instrument_id, "canceled": canceled, "failed": failed })),
    )
        .into_response()
}

/// `POST /orders`. An optional caller-supplied `client_order_id` makes the
/// submission idempotent (`submit::client_id`); a malformed one is rejected
/// up front rather than silently replaced by a server-minted id, because a
/// caller that believes it holds the key would otherwise never be able to
/// replay safely. `close_position` and the admin flatten path deliberately
/// keep passing `None` — they have no caller to mint a key for them.
async fn place(
    State(st): State<SubmitState>,
    Json(req): Json<OrderRequest>,
) -> axum::response::Response {
    let supplied_id = match req.client_order_id.as_deref() {
        None => None,
        Some(raw) => match client_id::validate(raw) {
            Ok(id) => Some(id.to_string()),
            Err(message) => {
                tracing::warn!(
                    code = "bad_client_order_id",
                    "rejected order: malformed caller-supplied client_order_id"
                );
                // Labelled distinctly from the risk-rejection path below so a
                // malformed-id reject doesn't hide inside the same bare
                // series on a dashboard (labelling idiom established in
                // reconcile/sweep.rs's `reconcile_pending_resolved`). The
                // bare `submit_rejections_total` used by the risk-rejection
                // path is left untouched — other dashboards may depend on
                // its existing (unlabelled) semantics.
                //
                // Deliberately writes no `order_rejections` audit row and
                // emits no rejection event: `client_order_id` is the primary
                // key of both, and there is no valid id to key on here — the
                // caller's supplied value failed validation before any
                // client_order_id could be established.
                metrics::counter!("submit_rejections_total", "reason" => "bad_client_order_id")
                    .increment(1);
                return (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({
                        "client_order_id": serde_json::Value::Null,
                        "status": "rejected",
                        "violations": [{
                            "code": "bad_client_order_id",
                            "message": message,
                        }],
                    })),
                )
                    .into_response();
            }
        },
    };
    submit_order(&st, req, supplied_id).await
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
    let Some(alpaca_venue) = inst.venues.get("alpaca") else {
        return err(
            StatusCode::NOT_FOUND,
            format!("no alpaca venue for {instrument_id}"),
        );
    };
    let position_symbol = position_lookup_symbol(alpaca_venue);
    let avail = match st.client.position_qty_available(&position_symbol).await {
        Ok(a) => a,
        Err(e) => return err(StatusCode::BAD_GATEWAY, format!("position: {e}")),
    };
    let Some((side, close_qty)) = close::closeable_side_qty(ledger, avail) else {
        return err(StatusCode::CONFLICT, "nothing closeable".into());
    };
    let tif = if asset_class == AssetClass::Crypto {
        "gtc"
    } else {
        "day"
    };
    let close_req = OrderRequest {
        instrument_id: instrument_id.clone(),
        side: side.into(),
        order_type: "market".into(),
        qty: Some(close_qty.to_string()),
        time_in_force: tif.into(),
        ..Default::default()
    };
    submit_order(&st, close_req, None).await
}

/// Shared place path: write-ahead → context → risk → submit.
pub(crate) async fn submit_order(
    st: &SubmitState,
    req: OrderRequest,
    supplied_id: Option<String>,
) -> axum::response::Response {
    let client_order_id = supplied_id.unwrap_or_else(order::new_client_order_id);

    match db::write_ahead(&st.pool, &client_order_id, &req, req.strategy_id.as_deref()).await {
        Ok(db::WriteAhead::Inserted) => {}
        // HAZARD (latent until a caller starts supplying client_order_id —
        // see place()/supplied_id above; no such caller exists yet): this
        // branch echoes the PRIOR row stored for this key without verifying
        // the replayed request matches it. A caller that reuses a
        // client_order_id with a DIFFERENT order body gets a 200 describing
        // the earlier order, while its new order is silently never placed.
        // `order_submissions.request` already stores the echo needed to
        // compare (`RequestEcho`, submit/db.rs) — a fingerprint comparison
        // that returns 409 on mismatch is the known fix, deliberately NOT
        // implemented here (canonical serialization and comparison semantics
        // deserve their own slice). Until that lands, any client minting its
        // own client_order_id MUST remint a new one on every edit to the
        // order and may reuse a key ONLY for a true retry of a
        // byte-identical request.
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
    let mut ctx = context::build_context(
        quote,
        asset_class,
        clock_open,
        common::time::now_unix_ns(),
        st.limits.clone(),
        st.max_quote_age_ns,
    );
    // Shortability gate inputs are needed only for a `sell` (the sole gated
    // side — a buy never opens a short), so we skip the extra broker/DB reads
    // otherwise. If the net-position read fails we leave the gate OFF (skip it)
    // rather than risk blocking a legitimate exit during a DB blip — the
    // broker's own submit-time rejection is the backstop.
    if req.side == "sell" {
        match db::net_position(&st.pool, &req.instrument_id).await {
            Ok(net) => {
                ctx.net_position = net;
                if let Some(sym) = &alpaca_symbol {
                    ctx.shortable = st
                        .shortability
                        .get_or_fetch(sym, || st.client.fetch_shortable(sym))
                        .await;
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, instrument_id = %req.instrument_id, "net_position read failed; skipping shortability gate");
            }
        }
    }
    ctx
}

fn err(code: StatusCode, msg: String) -> axum::response::Response {
    (code, Json(json!({ "error": msg }))).into_response()
}

/// The symbol to use for Alpaca POSITION lookups. Alpaca keys crypto positions
/// by the slashless form (`BTCUSD`) even though order submission uses the
/// slashed `BTC/USD`; equities use their plain symbol. Prefer the registry's
/// `order_stream_symbol` (the slashless form), falling back to `symbol`.
pub(crate) fn position_lookup_symbol(venue: &contracts::registry::Venue) -> String {
    venue
        .order_stream_symbol
        .clone()
        .unwrap_or_else(|| venue.symbol.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::registry::Registry;

    #[test]
    fn crypto_position_lookup_uses_slashless_stream_symbol() {
        let reg = Registry::load_default().unwrap();
        let v = reg.get("BTC-USD.X").unwrap().venues.get("alpaca").unwrap();
        assert_eq!(v.symbol, "BTC/USD");
        assert_eq!(position_lookup_symbol(v), "BTCUSD");
    }

    #[test]
    fn equity_position_lookup_falls_back_to_plain_symbol() {
        let reg = Registry::load_default().unwrap();
        let v = reg.get("AAPL.US").unwrap().venues.get("alpaca").unwrap();
        assert_eq!(position_lookup_symbol(v), "AAPL");
    }

    #[test]
    fn map_positions_resolves_alpaca_symbol_to_canonical_instrument_id() {
        let reg = Registry::load_default().unwrap();
        let raw = vec![crate::submit::alpaca::BrokerPosition {
            symbol: "AAPL".to_string(),
            qty: "10".to_string(),
            avg_entry_price: "150.25".to_string(),
        }];
        let views = map_positions(raw, &reg);
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].instrument_id, "AAPL.US");
        assert_eq!(views[0].qty, "10");
        assert_eq!(views[0].avg_price, "150.25");
    }

    #[test]
    fn map_positions_skips_an_unmapped_symbol_rather_than_failing_the_batch() {
        let reg = Registry::load_default().unwrap();
        let raw = vec![
            crate::submit::alpaca::BrokerPosition {
                symbol: "NOPE".to_string(),
                qty: "1".to_string(),
                avg_entry_price: "1".to_string(),
            },
            crate::submit::alpaca::BrokerPosition {
                symbol: "AAPL".to_string(),
                qty: "5".to_string(),
                avg_entry_price: "100".to_string(),
            },
        ];
        let views = map_positions(raw, &reg);
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].instrument_id, "AAPL.US");
    }

    #[test]
    fn map_positions_skips_a_non_decimal_qty_rather_than_failing_the_batch() {
        let reg = Registry::load_default().unwrap();
        let raw = vec![crate::submit::alpaca::BrokerPosition {
            symbol: "AAPL".to_string(),
            qty: "not-a-number".to_string(),
            avg_entry_price: "100".to_string(),
        }];
        assert!(map_positions(raw, &reg).is_empty());
    }

    #[test]
    fn map_equity_parses_both_fields() {
        let acct = crate::submit::alpaca::BrokerAccount {
            equity: "103508.771929824".to_string(),
            last_equity: "100000".to_string(),
        };
        let view = map_equity(acct).unwrap();
        assert_eq!(view.equity, "103508.771929824");
        assert_eq!(view.last_equity, "100000");
    }

    #[test]
    fn map_equity_rejects_a_non_decimal_field() {
        let acct = crate::submit::alpaca::BrokerAccount {
            equity: "garbage".to_string(),
            last_equity: "100000".to_string(),
        };
        assert!(map_equity(acct).is_none());
    }

    #[test]
    fn ids_to_cancel_for_symbol_returns_only_the_target_symbols_order_ids() {
        let raw: Vec<Box<serde_json::value::RawValue>> = vec![
            serde_json::value::RawValue::from_string(
                r#"{"id":"order-aapl-1","symbol":"AAPL","status":"new"}"#.to_string(),
            )
            .unwrap(),
            serde_json::value::RawValue::from_string(
                r#"{"id":"order-msft-1","symbol":"MSFT","status":"new"}"#.to_string(),
            )
            .unwrap(),
        ];
        let ids = ids_to_cancel_for_symbol(&raw, "AAPL");
        assert_eq!(ids, vec!["order-aapl-1".to_string()]);
    }

    #[test]
    fn ids_to_cancel_for_symbol_skips_a_malformed_element_not_the_batch() {
        // Valid JSON (a bare string), but not an order object — RawValue::from_string
        // requires syntactically valid JSON, so the malformed fixture must be
        // semantically wrong (not deserializable into OpenOrderRef) rather than
        // syntactically invalid JSON.
        let raw: Vec<Box<serde_json::value::RawValue>> = vec![
            serde_json::value::RawValue::from_string("\"not an object\"".to_string()).unwrap(),
            serde_json::value::RawValue::from_string(
                r#"{"id":"order-aapl-1","symbol":"AAPL","status":"new"}"#.to_string(),
            )
            .unwrap(),
        ];
        let ids = ids_to_cancel_for_symbol(&raw, "AAPL");
        assert_eq!(ids, vec!["order-aapl-1".to_string()]);
    }

    #[test]
    fn map_ledger_positions_renders_decimals_as_strings_verbatim() {
        let rows = vec![
            ("AAPL.US".to_string(), Decimal::from_str("10").unwrap()),
            ("BTC-USD.X".to_string(), Decimal::from_str("0.001").unwrap()),
            ("SOXL.US".to_string(), Decimal::from_str("-5").unwrap()),
        ];
        let views = map_ledger_positions(rows);
        assert_eq!(views.len(), 3);
        assert_eq!(views[0].instrument_id, "AAPL.US");
        assert_eq!(views[0].net_qty, "10");
        assert_eq!(views[1].net_qty, "0.001");
        // A short is a negative net, not an absent row.
        assert_eq!(views[2].net_qty, "-5");
    }

    #[test]
    fn map_ledger_positions_preserves_scale_rather_than_normalizing() {
        // "0.50" and "0.5" are the same number but not the same string. The
        // wire carries the ledger's own rendering; the UI compares as Decimal
        // (never as a string) and displays verbatim.
        let rows = vec![("AAPL.US".to_string(), Decimal::from_str("0.50").unwrap())];
        assert_eq!(map_ledger_positions(rows)[0].net_qty, "0.50");
    }

    #[test]
    fn map_ledger_positions_on_a_flat_book_is_empty_not_an_error() {
        assert!(map_ledger_positions(Vec::new()).is_empty());
    }
}
