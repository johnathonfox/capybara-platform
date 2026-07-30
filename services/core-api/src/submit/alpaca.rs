//! The Alpaca trading REST client — the ONLY place `core-api` calls the broker.
//! Every outbound call is `RateGate`-paced (paper ≈ 200 req/min; an SDK
//! 429-retry hang is worse than waiting for a slot). Mirrors the auth/pacing of
//! `feed-handlers::backfill`.

use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::value::RawValue;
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

/// One `GET /v2/positions` element — only the fields bot-runtime's `EvalCtx`
/// needs. Lenient (extra vendor fields ignored): vendor JSON is untrusted
/// intermediate data, not our strict strategy spec.
#[derive(Debug, Clone, Deserialize)]
pub struct BrokerPosition {
    pub symbol: String,
    pub qty: String,
    pub avg_entry_price: String,
}

/// The two `GET /v2/account` fields the daily-loss/max-drawdown kill switches
/// need: `equity` (current) and `last_equity` (prior market close — the
/// intraday kill-switch baseline).
#[derive(Debug, Clone, Deserialize)]
pub struct BrokerAccount {
    pub equity: String,
    pub last_equity: String,
}

/// One broker order's outcome from `DELETE /v2/orders`.
#[derive(Debug, Clone)]
pub struct CancelOutcome {
    pub broker_order_id: String,
    pub success: bool,
    pub http_status: String,
}

/// Default per-request timeout (seconds) for every Alpaca REST call, used
/// when `ALPACA_HTTP_TIMEOUT_SECS` is unset (see `submit::config`).
///
/// `reqwest::Client::new()` sets no request timeout at all, so a hung TCP
/// connection to Alpaca stalls forever. That used to surface as a
/// client-visible failure (an ingress timeout tearing down the handler
/// future); now that `/admin/panic`'s sweep runs detached in `tokio::spawn`
/// (Task 4), nothing above this client bounds a wedged call any more — the
/// call itself has to. This client is shared by the whole submit path (order
/// placement, position/quote lookups, cancels), not just the panic sweep, so
/// the value has to be generous enough not to abort a legitimately slow
/// Alpaca response and short enough that a wedge is caught in a useful
/// window rather than tying up the sweep (or a submit-path request) for an
/// unbounded time. 15s is several multiples of Alpaca's typical sub-second
/// response time even under load, while bounding a stuck call to a small
/// fraction of the minutes-long panic sweep it would otherwise stall.
pub const DEFAULT_HTTP_TIMEOUT_SECS: u64 = 15;

/// Default TCP connect timeout (seconds), used when
/// `ALPACA_CONNECT_TIMEOUT_SECS` is unset (see `submit::config`).
///
/// Kept separate from and shorter than [`DEFAULT_HTTP_TIMEOUT_SECS`]: a
/// stuck handshake should fail fast rather than eat most of the request
/// timeout before a single byte is ever sent. 5s comfortably covers a slow
/// TLS handshake without waiting anywhere near as long as a wedge would take
/// to be caught by the overall request timeout.
pub const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 5;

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

/// Query pairs for `GET /v2/orders`: all statuses, ascending, bounded by
/// `after` (RFC3339-Z from `after_ns`). Pure, so the bound formatting is
/// unit-tested without a network call.
pub fn orders_query(after_ns: i64, limit: u32) -> Vec<(&'static str, String)> {
    vec![
        ("status", "all".to_string()),
        ("direction", "asc".to_string()),
        ("limit", limit.to_string()),
        ("after", marketdata::time::unix_ns_to_rfc3339(after_ns)),
    ]
}

/// Query pairs for `GET /v2/orders` scoped to OPEN orders for one venue
/// symbol — backs the symbol-scoped cancel (`list_open_orders_for_symbol`).
/// Pure so the query shape is unit-tested without a network call.
pub fn open_orders_query(alpaca_symbol: &str) -> Vec<(&'static str, String)> {
    vec![
        ("status", "open".to_string()),
        ("symbols", alpaca_symbol.to_string()),
    ]
}

/// Query pairs for `GET /v2/orders` scoped to every OPEN order, account-wide
/// (no `symbols` filter) — backs the panic sweep's post-sweep mop-up
/// (`admin::panic`), which lists first and filters locally via
/// `cancel_scope::ids_to_mop_up` rather than trusting a vendor-side symbol
/// filter it doesn't need here. Pure so the query shape is unit-tested
/// without a network call.
pub fn open_orders_query_all() -> Vec<(&'static str, String)> {
    vec![("status", "open".to_string())]
}

/// Query pairs for `GET /v2/account/portfolio/history`. Both params optional;
/// Alpaca applies its own defaults when omitted. Display-only telemetry.
pub(crate) fn portfolio_history_query(
    period: Option<&str>,
    timeframe: Option<&str>,
) -> Vec<(&'static str, String)> {
    let mut q = Vec::new();
    if let Some(p) = period {
        q.push(("period", p.to_string()));
    }
    if let Some(t) = timeframe {
        q.push(("timeframe", t.to_string()));
    }
    q
}

/// Parse Alpaca's `DELETE /v2/orders` body: a JSON array of
/// `{"id": "...", "status": <string-or-number>}` (Alpaca has shipped both
/// forms across API versions). Pure so parsing is unit-tested without a
/// network call.
///
/// Resilient per-element: a genuinely malformed top-level body (not a JSON
/// array at all) is a total failure and returns `Err`. But a single
/// malformed *element* (missing `id`, non-numeric/absent `status`, etc.)
/// must not lose the report for the rest of the batch — the broker already
/// executed the cancels, so the operator still needs per-order visibility.
/// A bad element degrades to `success: false` with a best-effort id.
pub fn parse_cancel_all(body: &str) -> Result<Vec<CancelOutcome>, VendorError> {
    let elements: Vec<Value> = match serde_json::from_str::<Value>(body) {
        Ok(Value::Array(arr)) => arr,
        Ok(_) => return Err(VendorError::Parse("expected a JSON array".to_string())),
        Err(e) => return Err(VendorError::Parse(e.to_string())),
    };
    Ok(elements
        .into_iter()
        .map(|el| {
            let broker_order_id = el
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| "unknown".to_string());
            let status_str = match el.get("status") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Number(n)) => n.to_string(),
                Some(other) => other.to_string(),
                None => "null".to_string(),
            };
            let success = status_str
                .trim()
                .parse::<u16>()
                .map(|code| (200..300).contains(&code))
                .unwrap_or(false);
            CancelOutcome {
                broker_order_id,
                success,
                http_status: status_str,
            }
        })
        .collect())
}

/// Parse the `shortable` boolean out of an Alpaca `GET /v2/assets/{symbol}`
/// body. Lenient (extra vendor fields ignored — untrusted intermediate data);
/// a missing/non-boolean `shortable` field ⇒ `None` so the caller degrades to
/// the broker backstop rather than guessing. Pure, so it is unit-tested without
/// a network call.
pub fn parse_shortable(body: &str) -> Option<bool> {
    #[derive(Deserialize)]
    struct Asset {
        shortable: Option<bool>,
    }
    serde_json::from_str::<Asset>(body).ok()?.shortable
}

impl TradingClient {
    pub fn new(
        trading_base: String,
        data_base: String,
        key: String,
        secret: String,
        min_interval: Duration,
        timeout: Duration,
        connect_timeout: Duration,
    ) -> Self {
        Self {
            client: reqwest::Client::builder()
                .timeout(timeout)
                .connect_timeout(connect_timeout)
                .build()
                .expect("reqwest::Client::builder with only timeouts set never fails"),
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

    /// Cancel every open broker order. Not a new-order path — cancellation
    /// carries no risk exposure, so this goes direct to the broker (principle
    /// #2 only governs order *creation*). RateGate-paced like every other call.
    pub async fn cancel_all_orders(&self) -> Result<Vec<CancelOutcome>, VendorError> {
        self.pace().await;
        let url = format!("{}/v2/orders", self.trading_base.trim_end_matches('/'));
        let resp = self.auth(self.client.delete(&url)).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(VendorError::Status(status.as_u16(), text));
        }
        parse_cancel_all(&text)
    }

    /// Recent broker orders (all statuses) since `after_ns`, newest-window first.
    /// Returns raw JSON order objects so the low-level client stays ignorant of
    /// reconcile types; `reconcile::convert` parses each. RateGate-paced.
    pub async fn list_orders(
        &self,
        after_ns: i64,
        limit: u32,
    ) -> Result<Vec<Box<RawValue>>, VendorError> {
        self.pace().await;
        let url = format!("{}/v2/orders", self.trading_base.trim_end_matches('/'));
        let resp = self
            .auth(self.client.get(&url))
            .query(&orders_query(after_ns, limit))
            .send()
            .await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(VendorError::Status(status.as_u16(), text));
        }
        serde_json::from_str(&text).map_err(|e| VendorError::Parse(e.to_string()))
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

    /// The broker's per-asset `shortable` flag from `GET /v2/assets/{symbol}`.
    /// `Some(bool)` on a successful lookup; `None` on a 404 (unknown asset) or
    /// any vendor/parse error — the risk gate degrades gracefully on `None`
    /// (the broker's own submit-time rejection remains the backstop), so a
    /// transient failure never hard-blocks an order. RateGate-paced like every
    /// other outbound call.
    pub async fn fetch_shortable(&self, alpaca_symbol: &str) -> Option<bool> {
        self.pace().await;
        let url = format!(
            "{}/v2/assets/{}",
            self.trading_base.trim_end_matches('/'),
            alpaca_symbol.replace('/', "%2F")
        );
        let resp = match self.auth(self.client.get(&url)).send().await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(error = %e, symbol = %alpaca_symbol, "fetch_shortable request failed");
                return None;
            }
        };
        let status = resp.status();
        let text = resp.text().await.ok()?;
        if !status.is_success() {
            if status.as_u16() != 404 {
                tracing::warn!(status = status.as_u16(), symbol = %alpaca_symbol, "fetch_shortable non-success");
            }
            return None;
        }
        parse_shortable(&text)
    }

    /// Every open position on the account. Backs `GET /positions` (bot-runtime's
    /// `EvalCtx.positions` source). RateGate-paced like every other outbound call.
    pub async fn list_positions(&self) -> Result<Vec<BrokerPosition>, VendorError> {
        self.pace().await;
        let url = format!("{}/v2/positions", self.trading_base.trim_end_matches('/'));
        let resp = self.auth(self.client.get(&url)).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(VendorError::Status(status.as_u16(), text));
        }
        serde_json::from_str(&text).map_err(|e| VendorError::Parse(e.to_string()))
    }

    /// Account snapshot (`equity`/`last_equity`). Backs `GET /account/equity`
    /// (bot-runtime's `day_start_equity` baseline + sizing input).
    pub async fn get_account(&self) -> Result<BrokerAccount, VendorError> {
        self.pace().await;
        let url = format!("{}/v2/account", self.trading_base.trim_end_matches('/'));
        let resp = self.auth(self.client.get(&url)).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(VendorError::Status(status.as_u16(), text));
        }
        serde_json::from_str(&text).map_err(|e| VendorError::Parse(e.to_string()))
    }

    /// Every OPEN broker order for one venue symbol. Raw JSON objects, like
    /// `list_orders` — the caller re-filters by symbol itself
    /// (`cancel_scope::ids_to_cancel_for_symbol`) rather than trusting the vendor's own
    /// query-level filter alone. A DIFFERENT method from `list_orders` (not a
    /// widened signature): `list_orders(after_ns, limit)` already has its own
    /// caller in `reconcile/sweep.rs` that this task must not disturb.
    pub async fn list_open_orders_for_symbol(
        &self,
        alpaca_symbol: &str,
    ) -> Result<Vec<Box<RawValue>>, VendorError> {
        self.pace().await;
        let url = format!("{}/v2/orders", self.trading_base.trim_end_matches('/'));
        let resp = self
            .auth(self.client.get(&url))
            .query(&open_orders_query(alpaca_symbol))
            .send()
            .await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(VendorError::Status(status.as_u16(), text));
        }
        serde_json::from_str(&text).map_err(|e| VendorError::Parse(e.to_string()))
    }

    /// Every OPEN broker order, account-wide (no symbol filter). Backs the
    /// panic sweep's mop-up (`admin::panic`), which must list first and
    /// filter out its own just-submitted closes and any unenumerated
    /// instrument's orders BEFORE cancelling anything — see
    /// `cancel_scope::ids_to_mop_up`. Deliberately not `cancel_all_orders`
    /// (`DELETE /v2/orders`): that endpoint cannot express "cancel everything
    /// except these ids/symbols", which is exactly what the mop-up needs.
    pub async fn list_open_orders(&self) -> Result<Vec<Box<RawValue>>, VendorError> {
        self.pace().await;
        let url = format!("{}/v2/orders", self.trading_base.trim_end_matches('/'));
        let resp = self
            .auth(self.client.get(&url))
            .query(&open_orders_query_all())
            .send()
            .await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(VendorError::Status(status.as_u16(), text));
        }
        serde_json::from_str(&text).map_err(|e| VendorError::Parse(e.to_string()))
    }

    /// Cancel exactly one broker order by id (`DELETE /v2/orders/{id}`) — the
    /// symbol-scoped analogue of `cancel_all_orders`. New: `cancel_all_orders`
    /// (account-wide) must NEVER be used for a strategy-scoped Exit/Halt — a bot
    /// cancelling every other bot's/every manual resting order is a real
    /// blast-radius bug, not an acceptable shortcut (see this task's design note).
    pub async fn cancel_order_by_id(&self, broker_order_id: &str) -> Result<(), VendorError> {
        self.pace().await;
        let url = format!(
            "{}/v2/orders/{}",
            self.trading_base.trim_end_matches('/'),
            broker_order_id
        );
        let resp = self.auth(self.client.delete(&url)).send().await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await?;
            return Err(VendorError::Status(status.as_u16(), text));
        }
        Ok(())
    }

    /// Alpaca portfolio history (`GET /v2/account/portfolio/history`). Returns
    /// the vendor JSON verbatim — display-only chart data, never an execution
    /// input, so it is not parsed into decimals here (money is never a float).
    /// RateGate-paced like every other outbound call.
    pub async fn get_portfolio_history(
        &self,
        period: Option<&str>,
        timeframe: Option<&str>,
    ) -> Result<serde_json::Value, VendorError> {
        self.pace().await;
        let url = format!(
            "{}/v2/account/portfolio/history",
            self.trading_base.trim_end_matches('/')
        );
        let resp = self
            .auth(self.client.get(&url))
            .query(&portfolio_history_query(period, timeframe))
            .send()
            .await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(VendorError::Status(status.as_u16(), text));
        }
        serde_json::from_str(&text).map_err(|e| VendorError::Parse(e.to_string()))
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

    #[test]
    fn orders_query_requests_all_statuses_ascending() {
        let q = orders_query(1_704_187_800_000_000_000, 500);
        assert!(q.contains(&("status", "all".to_string())));
        assert!(q.contains(&("direction", "asc".to_string())));
        assert!(q.contains(&("limit", "500".to_string())));
        assert!(q
            .iter()
            .any(|(k, v)| *k == "after" && v.starts_with("2024-01-02T09:30:00")));
    }

    #[test]
    fn parse_cancel_all_marks_2xx_as_success_and_others_as_failure() {
        let body = r#"[{"id":"o1","status":"200"},{"id":"o2","status":"422"}]"#;
        let outcomes = parse_cancel_all(body).unwrap();
        assert_eq!(outcomes.len(), 2);
        assert!(outcomes[0].success);
        assert_eq!(outcomes[0].broker_order_id, "o1");
        assert!(!outcomes[1].success);
        assert_eq!(outcomes[1].http_status, "422");
    }

    #[test]
    fn parse_cancel_all_accepts_numeric_status_field() {
        let body = r#"[{"id":"o3","status":200}]"#;
        let outcomes = parse_cancel_all(body).unwrap();
        assert!(outcomes[0].success);
    }

    #[test]
    fn parse_cancel_all_rejects_malformed_json() {
        assert!(matches!(
            parse_cancel_all("not json"),
            Err(VendorError::Parse(_))
        ));
    }

    #[test]
    fn parse_cancel_all_empty_array_is_empty_outcomes() {
        assert!(parse_cancel_all("[]").unwrap().is_empty());
    }

    #[test]
    fn parse_cancel_all_degrades_one_bad_element_not_the_batch() {
        // Element 1 is well-formed; element 2 is missing `id` and has a
        // null `status` — it must degrade, not fail the whole cancel report.
        let body = r#"[{"id":"o1","status":200},{"status":null}]"#;
        let outcomes = parse_cancel_all(body).expect("one bad element must not fail the batch");
        assert_eq!(outcomes.len(), 2);
        assert!(outcomes[0].success);
        assert_eq!(outcomes[0].broker_order_id, "o1");
        assert!(!outcomes[1].success);
        assert_eq!(outcomes[1].broker_order_id, "unknown");
    }

    #[test]
    fn broker_position_decodes_minimal_shape_ignoring_extra_fields() {
        let json = r#"{"symbol":"AAPL","qty":"10","avg_entry_price":"150.25","asset_class":"us_equity","side":"long"}"#;
        let pos: BrokerPosition = serde_json::from_str(json).unwrap();
        assert_eq!(pos.symbol, "AAPL");
        assert_eq!(pos.qty, "10");
        assert_eq!(pos.avg_entry_price, "150.25");
    }

    #[test]
    fn broker_account_decodes_minimal_shape_ignoring_extra_fields() {
        let json = r#"{"id":"x","equity":"103508.77","last_equity":"100000.00","cash":"5000"}"#;
        let acct: BrokerAccount = serde_json::from_str(json).unwrap();
        assert_eq!(acct.equity, "103508.77");
        assert_eq!(acct.last_equity, "100000.00");
    }

    #[test]
    fn parse_shortable_reads_the_flag_both_ways() {
        assert_eq!(
            parse_shortable(r#"{"symbol":"AAPL","shortable":true,"tradable":true}"#),
            Some(true)
        );
        assert_eq!(
            parse_shortable(r#"{"symbol":"SOXL","shortable":false}"#),
            Some(false)
        );
    }

    #[test]
    fn parse_shortable_missing_or_malformed_is_none() {
        assert_eq!(parse_shortable(r#"{"symbol":"AAPL"}"#), None);
        assert_eq!(parse_shortable("not json"), None);
    }

    #[test]
    fn open_orders_query_scopes_to_status_open_and_the_given_symbol() {
        let q = open_orders_query("AAPL");
        assert!(q.contains(&("status", "open".to_string())));
        assert!(q.contains(&("symbols", "AAPL".to_string())));
    }

    #[test]
    fn open_orders_query_all_scopes_to_status_open_with_no_symbol_filter() {
        let q = open_orders_query_all();
        assert!(q.contains(&("status", "open".to_string())));
        assert!(
            !q.iter().any(|(k, _)| *k == "symbols"),
            "the account-wide mop-up query must not filter by symbol -- \
             filtering happens locally in cancel_scope::ids_to_mop_up: {q:?}"
        );
    }

    #[test]
    fn portfolio_history_query_builds_only_supplied_params() {
        assert_eq!(
            portfolio_history_query(None, None),
            Vec::<(&str, String)>::new()
        );
        assert_eq!(
            portfolio_history_query(Some("1M"), Some("1D")),
            vec![
                ("period", "1M".to_string()),
                ("timeframe", "1D".to_string())
            ]
        );
    }

    #[tokio::test]
    async fn list_open_orders_for_symbol_and_cancel_order_by_id_hit_the_right_urls() {
        use axum::{
            extract::Path,
            routing::{delete, get},
            Json, Router,
        };
        use std::sync::{Arc, Mutex};

        let canceled_ids: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let canceled_ids2 = canceled_ids.clone();

        let app = Router::new()
            .route(
                "/v2/orders",
                get(
                    |axum::extract::Query(params): axum::extract::Query<
                        std::collections::HashMap<String, String>,
                    >| async move {
                        assert_eq!(params.get("status").map(String::as_str), Some("open"));
                        assert_eq!(params.get("symbols").map(String::as_str), Some("AAPL"));
                        Json(serde_json::json!([
                            { "id": "order-1", "symbol": "AAPL", "status": "new" }
                        ]))
                    },
                ),
            )
            .route(
                "/v2/orders/{id}",
                delete(move |Path(id): Path<String>| {
                    let canceled_ids = canceled_ids2.clone();
                    async move {
                        canceled_ids.lock().unwrap().push(id);
                        axum::http::StatusCode::NO_CONTENT
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let client = TradingClient::new(
            format!("http://{addr}"),
            format!("http://{addr}"),
            "key".to_string(),
            "secret".to_string(),
            std::time::Duration::from_millis(0),
            std::time::Duration::from_secs(DEFAULT_HTTP_TIMEOUT_SECS),
            std::time::Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS),
        );

        let orders = client.list_open_orders_for_symbol("AAPL").await.unwrap();
        assert_eq!(orders.len(), 1);

        client.cancel_order_by_id("order-1").await.unwrap();
        assert_eq!(
            canceled_ids.lock().unwrap().as_slice(),
            ["order-1".to_string()]
        );
    }
}
