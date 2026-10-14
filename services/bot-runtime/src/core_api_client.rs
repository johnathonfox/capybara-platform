//! The bot's ONLY path to the broker (principle #2): every call goes through
//! core-api's HTTP surface, bearer-token-authenticated (Task 4). `CoreApiClient`
//! is a trait so `sink.rs`/`driver.rs` are generic over it — tests inject a
//! fake without touching the network; `HttpCoreApiClient` is the live impl.

use rust_decimal::Decimal;
use serde::Deserialize;
use std::str::FromStr;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreApiError {
    #[error("http: {0}")]
    Http(#[from] reqwest::Error),
    #[error("core-api returned {0}: {1}")]
    Status(u16, String),
    #[error("parse: {0}")]
    Parse(String),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EquitySnapshot {
    pub equity: Decimal,
    pub last_equity: Decimal,
}

/// The bot's one broker-facing surface. `submit_order` takes an already-built
/// JSON body (Task 8 builds it); every other call is a fixed shape.
/// `cancel_orders` is deliberately SYMBOL-SCOPED (`instrument_id`) — there is
/// no account-wide cancel here; an account-wide cancel from a bot would cancel
/// every other bot's/every manual resting order on a shared paper account
/// (coordinator-rejected design; see Task 3's/Task 8's design notes).
///
/// Internal trait: only this crate's own `sink.rs`/`driver.rs` implement or
/// consume it, and it never crosses a crate boundary as a `dyn` object, so
/// the `async_fn_in_trait` lint's caller-specified auto-trait-bound concerns
/// don't apply here.
#[allow(async_fn_in_trait)]
pub trait CoreApiClient {
    async fn submit_order(&self, order: &serde_json::Value) -> Result<(), CoreApiError>;
    /// Close a position. `cancel_resting` asks core-api to cancel the
    /// instrument's resting orders FIRST, inside the instrument lock it
    /// already holds for the close (#168).
    ///
    /// A crypto exit needs that cancel -- a resting stop_limit reserves the
    /// whole position, so the close would otherwise find nothing to sell
    /// (R-BL10) -- and it must not be a separate call. Two calls left the lock
    /// free between them, which is the window the protection sweep armed a
    /// mid-close position in on 2026-09-16.
    ///
    /// If the cancel fails, core-api refuses the close: the stop stays resting
    /// and the position stays protected.
    async fn close_position(
        &self,
        instrument_id: &str,
        cancel_resting: bool,
    ) -> Result<(), CoreApiError>;
    /// Symbol-scoped cancel with NO close. The operator-shaped action; an exit
    /// uses [`CoreApiClient::close_position`]'s flag instead, so the two never
    /// straddle a lock boundary.
    async fn cancel_orders(&self, instrument_id: &str) -> Result<(), CoreApiError>;
    async fn get_positions(&self) -> Result<Vec<spec_engine::Position>, CoreApiError>;
    async fn get_equity(&self) -> Result<EquitySnapshot, CoreApiError>;
    /// This strategy's own orders the broker still holds open (#154) --
    /// core-api's `GET /orders/working`.
    async fn get_working_orders(
        &self,
        strategy_id: &str,
    ) -> Result<Vec<OwnWorkingOrder>, CoreApiError>;
    /// Cancel one of this strategy's own open orders by client order id --
    /// core-api's `POST /orders/working/cancel`, which refuses an order this
    /// strategy did not place.
    async fn cancel_working_order(
        &self,
        strategy_id: &str,
        client_order_id: &str,
    ) -> Result<(), CoreApiError>;
}

/// One of this strategy's own open orders: what the interpreter needs
/// ([`OwnWorkingOrder::order`]) plus the id a cancel needs, which never enters
/// spec-engine.
#[derive(Debug, Clone, PartialEq)]
pub struct OwnWorkingOrder {
    pub order: spec_engine::WorkingOrder,
    pub client_order_id: String,
}

#[derive(Deserialize)]
struct WorkingOrderView {
    instrument_id: String,
    side: String,
    client_order_id: String,
    submitted_ns: i64,
}

/// core-api reports the broker's own `"buy"`/`"sell"`. Anything else fails the
/// read, so the bar is skipped rather than decided on an order we cannot place
/// on a side.
fn parse_order_side(side: &str) -> Result<spec_engine::OrderSide, CoreApiError> {
    match side {
        "buy" => Ok(spec_engine::OrderSide::Buy),
        "sell" => Ok(spec_engine::OrderSide::Sell),
        other => Err(CoreApiError::Parse(format!("unknown order side {other:?}"))),
    }
}

#[derive(Deserialize)]
struct PositionView {
    instrument_id: String,
    qty: String,
    avg_price: String,
}

#[derive(Deserialize)]
struct EquityView {
    equity: String,
    last_equity: String,
}

#[derive(Clone)]
pub struct HttpCoreApiClient {
    http: reqwest::Client,
    base_url: String,
    bearer_token: String,
}

impl HttpCoreApiClient {
    pub fn new(base_url: String, bearer_token: String) -> Self {
        Self {
            http: reqwest::Client::new(),
            base_url,
            bearer_token,
        }
    }

    fn auth(&self, rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        rb.bearer_auth(&self.bearer_token)
    }

    async fn post_ok(
        &self,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<(), CoreApiError> {
        let url = format!("{}{path}", self.base_url.trim_end_matches('/'));
        let mut rb = self.auth(self.http.post(&url));
        if let Some(b) = body {
            rb = rb.json(b);
        }
        let resp = rb.send().await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(CoreApiError::Status(status.as_u16(), text));
        }
        Ok(())
    }
}

impl CoreApiClient for HttpCoreApiClient {
    async fn submit_order(&self, order: &serde_json::Value) -> Result<(), CoreApiError> {
        self.post_ok("/orders", Some(order)).await
    }

    async fn close_position(
        &self,
        instrument_id: &str,
        cancel_resting: bool,
    ) -> Result<(), CoreApiError> {
        // Omitted entirely when false, so an exit that wants no pre-close
        // cancel is byte-identical on the wire to every close sent before
        // #168 -- core-api's `CloseRequest` defaults the field.
        let body = cancel_resting.then(|| serde_json::json!({ "cancel_resting": true }));
        self.post_ok(&format!("/positions/{instrument_id}/close"), body.as_ref())
            .await
    }

    async fn cancel_orders(&self, instrument_id: &str) -> Result<(), CoreApiError> {
        self.post_ok(&format!("/positions/{instrument_id}/cancel-orders"), None)
            .await
    }

    async fn get_positions(&self) -> Result<Vec<spec_engine::Position>, CoreApiError> {
        let url = format!("{}/positions", self.base_url.trim_end_matches('/'));
        let resp = self.auth(self.http.get(&url)).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(CoreApiError::Status(status.as_u16(), text));
        }
        let views: Vec<PositionView> =
            serde_json::from_str(&text).map_err(|e| CoreApiError::Parse(e.to_string()))?;
        views
            .into_iter()
            .map(|v| {
                Ok(spec_engine::Position {
                    symbol: v.instrument_id,
                    qty: Decimal::from_str(&v.qty)
                        .map_err(|e| CoreApiError::Parse(e.to_string()))?,
                    avg_price: Decimal::from_str(&v.avg_price)
                        .map_err(|e| CoreApiError::Parse(e.to_string()))?,
                })
            })
            .collect()
    }

    async fn get_working_orders(
        &self,
        strategy_id: &str,
    ) -> Result<Vec<OwnWorkingOrder>, CoreApiError> {
        let url = format!("{}/orders/working", self.base_url.trim_end_matches('/'));
        let resp = self
            .auth(self.http.get(&url))
            .query(&[("strategy_id", strategy_id)])
            .send()
            .await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(CoreApiError::Status(status.as_u16(), text));
        }
        let views: Vec<WorkingOrderView> =
            serde_json::from_str(&text).map_err(|e| CoreApiError::Parse(e.to_string()))?;
        views
            .into_iter()
            .map(|v| {
                Ok(OwnWorkingOrder {
                    order: spec_engine::WorkingOrder {
                        symbol: v.instrument_id,
                        side: parse_order_side(&v.side)?,
                        submitted_ns: v.submitted_ns,
                    },
                    client_order_id: v.client_order_id,
                })
            })
            .collect()
    }

    async fn cancel_working_order(
        &self,
        strategy_id: &str,
        client_order_id: &str,
    ) -> Result<(), CoreApiError> {
        self.post_ok(
            "/orders/working/cancel",
            Some(&serde_json::json!({
                "strategy_id": strategy_id,
                "client_order_id": client_order_id,
            })),
        )
        .await
    }

    async fn get_equity(&self) -> Result<EquitySnapshot, CoreApiError> {
        let url = format!("{}/account/equity", self.base_url.trim_end_matches('/'));
        let resp = self.auth(self.http.get(&url)).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(CoreApiError::Status(status.as_u16(), text));
        }
        let view: EquityView =
            serde_json::from_str(&text).map_err(|e| CoreApiError::Parse(e.to_string()))?;
        Ok(EquitySnapshot {
            equity: Decimal::from_str(&view.equity)
                .map_err(|e| CoreApiError::Parse(e.to_string()))?,
            last_equity: Decimal::from_str(&view.last_equity)
                .map_err(|e| CoreApiError::Parse(e.to_string()))?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{extract::Request, routing::get, Json, Router};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    async fn spawn_stub(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn get_positions_parses_the_response_and_sends_the_bearer_token() {
        let saw_token = Arc::new(AtomicBool::new(false));
        let saw_token2 = saw_token.clone();
        let app = Router::new().route(
            "/positions",
            get(move |req: Request| {
                let saw_token = saw_token2.clone();
                async move {
                    let ok = req
                        .headers()
                        .get("authorization")
                        .map(|v| v == "Bearer test-token")
                        .unwrap_or(false);
                    saw_token.store(ok, Ordering::SeqCst);
                    Json(serde_json::json!([
                        { "instrument_id": "AAPL.US", "qty": "10", "avg_price": "150.25" }
                    ]))
                }
            }),
        );
        let base = spawn_stub(app).await;

        let client = HttpCoreApiClient::new(base, "test-token".to_string());
        let positions = client.get_positions().await.unwrap();

        assert_eq!(positions.len(), 1);
        assert_eq!(positions[0].symbol, "AAPL.US");
        assert_eq!(positions[0].qty, Decimal::from(10));
        assert_eq!(positions[0].avg_price, Decimal::new(15025, 2));
        assert!(saw_token.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn get_equity_parses_both_fields() {
        let app = Router::new().route(
            "/account/equity",
            get(|| async {
                Json(serde_json::json!({ "equity": "103508.771929824", "last_equity": "100000" }))
            }),
        );
        let base = spawn_stub(app).await;

        let client = HttpCoreApiClient::new(base, "t".to_string());
        let snap = client.get_equity().await.unwrap();

        assert_eq!(snap.equity, "103508.771929824".parse::<Decimal>().unwrap());
        assert_eq!(snap.last_equity, Decimal::from(100_000));
    }

    #[tokio::test]
    async fn get_working_orders_asks_for_this_strategy_and_parses_sides() {
        let asked = Arc::new(Mutex::new(String::new()));
        let asked2 = asked.clone();
        let app = Router::new().route(
            "/orders/working",
            get(move |req: Request| {
                let asked = asked2.clone();
                async move {
                    *asked.lock().unwrap() = req.uri().query().unwrap_or_default().to_string();
                    Json(serde_json::json!([
                        { "instrument_id": "BTC-USD.X", "side": "buy",
                          "client_order_id": "capy-1", "status": "new",
                          "submitted_ns": 1_789_618_371_429_837_000i64 },
                        { "instrument_id": "AAPL.US", "side": "sell",
                          "client_order_id": "capy-2", "status": "accepted",
                          "submitted_ns": 7 }
                    ]))
                }
            }),
        );
        let base = spawn_stub(app).await;

        let client = HttpCoreApiClient::new(base, "t".to_string());
        let working = client.get_working_orders("btc reversion").await.unwrap();

        assert_eq!(*asked.lock().unwrap(), "strategy_id=btc+reversion");
        assert_eq!(
            working,
            vec![
                OwnWorkingOrder {
                    order: spec_engine::WorkingOrder {
                        symbol: "BTC-USD.X".into(),
                        side: spec_engine::OrderSide::Buy,
                        submitted_ns: 1_789_618_371_429_837_000,
                    },
                    client_order_id: "capy-1".into(),
                },
                OwnWorkingOrder {
                    order: spec_engine::WorkingOrder {
                        symbol: "AAPL.US".into(),
                        side: spec_engine::OrderSide::Sell,
                        submitted_ns: 7,
                    },
                    client_order_id: "capy-2".into(),
                },
            ]
        );
    }

    #[tokio::test]
    async fn cancel_working_order_posts_the_strategy_and_the_id() {
        let seen = Arc::new(Mutex::new(serde_json::Value::Null));
        let seen2 = seen.clone();
        let app = Router::new().route(
            "/orders/working/cancel",
            axum::routing::post(move |Json(body): Json<serde_json::Value>| {
                let seen = seen2.clone();
                async move {
                    *seen.lock().unwrap() = body;
                    Json(serde_json::json!({ "canceled": "broker-1" }))
                }
            }),
        );
        let base = spawn_stub(app).await;
        let client = HttpCoreApiClient::new(base, "t".to_string());
        client.cancel_working_order("rsi", "capy-9").await.unwrap();
        assert_eq!(
            *seen.lock().unwrap(),
            serde_json::json!({ "strategy_id": "rsi", "client_order_id": "capy-9" })
        );
    }

    #[tokio::test]
    async fn an_unknown_order_side_fails_the_working_order_read() {
        let app = Router::new().route(
            "/orders/working",
            get(|| async {
                Json(serde_json::json!([{ "instrument_id": "AAPL.US", "side": "short", "client_order_id": "capy-3", "submitted_ns": 1 }]))
            }),
        );
        let base = spawn_stub(app).await;
        let client = HttpCoreApiClient::new(base, "t".to_string());
        let err = client.get_working_orders("s").await.unwrap_err();
        assert!(matches!(err, CoreApiError::Parse(_)), "{err:?}");
    }

    /// Gap #25 made `GET /positions` rows carry the broker's valuation
    /// (strings, or null when the broker omits one). This is the exact body
    /// core-api serves for the captured positions frame
    /// (`core-api/tests/positions_http_it.rs`), plus a row whose valuation is
    /// all null. bot-runtime reads only the first three fields, so both still
    /// decode, unchanged.
    #[tokio::test]
    async fn get_positions_ignores_the_valuation_fields_core_api_added() {
        let app = Router::new().route(
            "/positions",
            get(|| async {
                Json(serde_json::json!([
                    {
                        "instrument_id": "BTC-USD.X",
                        "qty": "0.00022948",
                        "avg_price": "63906.79",
                        "side": "long",
                        "market_value": "14.672674",
                        "cost_basis": "14.66533",
                        "unrealized_pl": "0.007344",
                        "unrealized_plpc": "0.0005",
                        "current_price": "63938.79"
                    },
                    {
                        "instrument_id": "AAPL.US",
                        "qty": "-2",
                        "avg_price": "200.25",
                        "side": null,
                        "market_value": null,
                        "cost_basis": null,
                        "unrealized_pl": null,
                        "unrealized_plpc": null,
                        "current_price": null
                    }
                ]))
            }),
        );
        let base = spawn_stub(app).await;
        let positions = HttpCoreApiClient::new(base, "t".to_string())
            .get_positions()
            .await
            .unwrap();
        assert_eq!(positions.len(), 2);
        assert_eq!(positions[0].symbol, "BTC-USD.X");
        assert_eq!(positions[0].qty, Decimal::new(22948, 8));
        assert_eq!(positions[0].avg_price, Decimal::new(6390679, 2));
        assert_eq!(positions[1].qty, Decimal::from(-2));
    }

    #[tokio::test]
    async fn get_positions_surfaces_a_non_2xx_status_as_an_error() {
        let app = Router::new().route(
            "/positions",
            get(|| async { (axum::http::StatusCode::BAD_GATEWAY, "vendor down") }),
        );
        let base = spawn_stub(app).await;

        let client = HttpCoreApiClient::new(base, "t".to_string());
        let err = client.get_positions().await.unwrap_err();
        assert!(matches!(err, CoreApiError::Status(502, _)));
    }
}
