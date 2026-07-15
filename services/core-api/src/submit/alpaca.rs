//! The Alpaca trading REST client — the ONLY place `core-api` calls the broker.
//! Every outbound call is `RateGate`-paced (paper ≈ 200 req/min; an SDK
//! 429-retry hang is worse than waiting for a slot). Mirrors the auth/pacing of
//! `feed-handlers::backfill`.

use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::Value;
use std::str::FromStr;
use std::time::Duration;
use thiserror::Error;
use tokio::sync::Mutex;

use common::rate::RateGate;
use contracts::registry::AssetClass;

#[derive(Debug, Error)]
pub enum VendorError {
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("alpaca returned {0}: {1}")]
    Status(u16, String),
    #[error("parse error: {0}")]
    Parse(String),
}

pub struct PlacedOrder {
    pub broker_order_id: String,
}

pub struct TradingClient {
    client: reqwest::Client,
    trading_base: String,
    data_base: String,
    key: String,
    secret: String,
    gate: Mutex<RateGate>,
}

/// Alpaca's latest-quote URL. Equities: `/v2/stocks/{sym}/quotes/latest`.
/// Crypto: `/v1beta3/crypto/us/latest/quotes?symbols={sym}` (slash encoded).
pub fn quote_url(data_base: &str, alpaca_symbol: &str, asset_class: AssetClass) -> String {
    let base = data_base.trim_end_matches('/');
    match asset_class {
        AssetClass::Crypto => format!(
            "{base}/v1beta3/crypto/us/latest/quotes?symbols={}",
            alpaca_symbol.replace('/', "%2F")
        ),
        _ => format!("{base}/v2/stocks/{alpaca_symbol}/quotes/latest"),
    }
}

impl TradingClient {
    pub fn new(
        trading_base: String,
        data_base: String,
        key: String,
        secret: String,
        min_interval: Duration,
    ) -> Self {
        Self {
            client: reqwest::Client::new(),
            trading_base,
            data_base,
            key,
            secret,
            gate: Mutex::new(RateGate::new(min_interval)),
        }
    }

    async fn pace(&self) {
        self.gate.lock().await.wait().await;
    }

    fn auth(&self, rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        rb.header("APCA-API-KEY-ID", &self.key)
            .header("APCA-API-SECRET-KEY", &self.secret)
    }

    pub async fn place_order(&self, body: &Value) -> Result<PlacedOrder, VendorError> {
        self.pace().await;
        let url = format!("{}/v2/orders", self.trading_base.trim_end_matches('/'));
        let resp = self.auth(self.client.post(&url)).json(body).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(VendorError::Status(status.as_u16(), text));
        }
        #[derive(Deserialize)]
        struct Placed {
            id: String,
        }
        let placed: Placed =
            serde_json::from_str(&text).map_err(|e| VendorError::Parse(e.to_string()))?;
        Ok(PlacedOrder {
            broker_order_id: placed.id,
        })
    }

    /// Returns the raw quote body for `context::parse_latest_quote`, or `None`
    /// on a 404. Crypto responses wrap quotes under `quotes.{sym}`; we reshape
    /// to the same `{"quote":{...}}` the parser expects.
    pub async fn latest_quote(
        &self,
        alpaca_symbol: &str,
        asset_class: AssetClass,
    ) -> Result<Option<String>, VendorError> {
        self.pace().await;
        let url = quote_url(&self.data_base, alpaca_symbol, asset_class);
        let resp = self.auth(self.client.get(&url)).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if status.as_u16() == 404 {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(VendorError::Status(status.as_u16(), text));
        }
        if asset_class == AssetClass::Crypto {
            let v: Value =
                serde_json::from_str(&text).map_err(|e| VendorError::Parse(e.to_string()))?;
            let inner = v.get("quotes").and_then(|q| q.get(alpaca_symbol)).cloned();
            return Ok(inner.map(|q| serde_json::json!({ "quote": q }).to_string()));
        }
        Ok(Some(text))
    }

    pub async fn clock_open(&self) -> Result<Option<bool>, VendorError> {
        self.pace().await;
        let url = format!("{}/v2/clock", self.trading_base.trim_end_matches('/'));
        let resp = self.auth(self.client.get(&url)).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(VendorError::Status(status.as_u16(), text));
        }
        Ok(crate::submit::context::parse_clock_open(&text))
    }

    /// `qty_available` for a held position; a 404 (no position) ⇒ zero.
    pub async fn position_qty_available(
        &self,
        alpaca_symbol: &str,
    ) -> Result<Decimal, VendorError> {
        self.pace().await;
        let url = format!(
            "{}/v2/positions/{}",
            self.trading_base.trim_end_matches('/'),
            alpaca_symbol.replace('/', "%2F")
        );
        let resp = self.auth(self.client.get(&url)).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if status.as_u16() == 404 {
            return Ok(Decimal::ZERO);
        }
        if !status.is_success() {
            return Err(VendorError::Status(status.as_u16(), text));
        }
        #[derive(Deserialize)]
        struct Pos {
            qty_available: Option<String>,
        }
        let pos: Pos =
            serde_json::from_str(&text).map_err(|e| VendorError::Parse(e.to_string()))?;
        match pos.qty_available {
            Some(q) => Decimal::from_str(&q).map_err(|e| VendorError::Parse(e.to_string())),
            None => Ok(Decimal::ZERO),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::registry::AssetClass;

    #[test]
    fn equity_quote_url_uses_stocks_endpoint() {
        let u = quote_url("https://data.alpaca.markets", "AAPL", AssetClass::UsEquity);
        assert_eq!(
            u,
            "https://data.alpaca.markets/v2/stocks/AAPL/quotes/latest"
        );
    }

    #[test]
    fn crypto_quote_url_uses_crypto_endpoint_and_encodes_slash() {
        let u = quote_url("https://data.alpaca.markets", "BTC/USD", AssetClass::Crypto);
        assert!(
            u.contains("/v1beta3/crypto/us/latest/quotes?symbols=BTC%2FUSD"),
            "url was {u}"
        );
    }
}
