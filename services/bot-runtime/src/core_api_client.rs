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
    async fn close_position(&self, instrument_id: &str) -> Result<(), CoreApiError>;
    async fn cancel_orders(&self, instrument_id: &str) -> Result<(), CoreApiError>;
    async fn get_positions(&self) -> Result<Vec<spec_engine::Position>, CoreApiError>;
    async fn get_equity(&self) -> Result<EquitySnapshot, CoreApiError>;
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

    async fn close_position(&self, instrument_id: &str) -> Result<(), CoreApiError> {
        self.post_ok(&format!("/positions/{instrument_id}/close"), None)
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
    use std::sync::Arc;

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
