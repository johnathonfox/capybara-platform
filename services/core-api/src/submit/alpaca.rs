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

/// Fold the SDK's error into ours, keeping the STATUS/BODY split intact.
///
/// That split is load-bearing well beyond logging: the submit path branches on
/// the code (a 403 `40310000` is not a 422 is not a 429), and the protective
/// path resolves an ambiguous failure by re-reading the client order id rather
/// than by parsing vendor text. Collapsing everything to a string would break
/// both.
impl From<alpaca_rs_client::Error> for VendorError {
    fn from(e: alpaca_rs_client::Error) -> Self {
        match e {
            alpaca_rs_client::Error::Api {
                status, message, ..
            } => VendorError::Status(status, message),
            alpaca_rs_client::Error::Json(inner) => VendorError::Parse(inner.to_string()),
            other => VendorError::Parse(other.to_string()),
        }
    }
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
    /// The vendor SDK. Owns HTTP, auth and response typing for the calls that
    /// have been migrated onto it.
    ///
    /// It is deliberately BEHIND this type rather than exposed: the SDK retries
    /// 429 with backoff and has no client-side pacing, which is the exact
    /// SDK-retry-hang `RateGate` exists to prevent (paper ≈ 200 req/min). Every
    /// call still goes through `pace()` first, so the SDK's retry is a backstop
    /// for a slot we already waited for, never the primary limiter.
    sdk: alpaca_rs_client::trading::TradingClient,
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

/// Query pairs for `GET /v2/orders` scoped to every order for one symbol that
/// might still be LIVE — backs the protection sweep's "is this position
/// guarded?" read.
///
/// **Deliberately `status=all`, not `status=open`.** Alpaca's `open` filter
/// EXCLUDES `held`, and in a full OCO bracket the stop leg sits `held` while
/// the take-profit is `new` — so `status=open` returns the take-profit and
/// hides the very leg that constitutes the protection. Measured live
/// 2026-08-21 on a real SOXL bracket: `?status=open` returned one `limit`
/// order; the `stop` at 114.15 was there the whole time with `status=held`.
///
/// Reading the protection off that would have called a guarded position
/// unprotected and stacked a second stop onto its bracket. The caller filters
/// with [`is_live_order_status`], whose allow-list already contains `held` —
/// the predicate was never wrong, the query starved it.
///
/// NOT shared with `open_orders_query`: that one backs the symbol-scoped
/// CANCEL, where widening the set changes what gets cancelled. Two callers,
/// two questions, two queries.
pub fn live_orders_query(alpaca_symbol: &str) -> Vec<(&'static str, String)> {
    vec![
        ("status", "all".to_string()),
        ("symbols", alpaca_symbol.to_string()),
        ("direction", "desc".to_string()),
        ("limit", OPEN_ORDERS_PAGE_LIMIT.to_string()),
    ]
}

/// Alpaca's maximum page size for `GET /v2/orders`. Left unset, Alpaca
/// defaults to `limit=50, direction=desc` (newest first) — on any book above
/// 50 open orders that silently drops the OLDEST ones, which is exactly the
/// stale resting entry the panic sweep's mop-up (`admin::panic::mop_up`)
/// exists to catch. [`open_orders_query_all`] always sends this explicitly.
pub const OPEN_ORDERS_PAGE_LIMIT: u32 = 500;

/// Sanity cap on paging iterations for [`TradingClient::list_open_orders`] --
/// guards against an unbounded loop if the paging cursor ever stops
/// advancing (see [`should_fetch_next_page`]'s doc). At
/// [`OPEN_ORDERS_PAGE_LIMIT`] per page this is generously above any credible
/// book size (CLAUDE.md's own assumed ceiling is 20 instruments × a handful
/// of legs each); hitting it is loud — an `Err` — never a silent truncation.
pub const MAX_OPEN_ORDERS_PAGES: usize = 200;

/// Query pairs for `GET /v2/orders` scoped to every OPEN order, account-wide
/// (no `symbols` filter) — backs the panic sweep's post-sweep mop-up
/// (`admin::panic`), which lists first and filters locally via
/// `cancel_scope::ids_to_mop_up` rather than trusting a vendor-side symbol
/// filter it doesn't need here. Pure so the query shape is unit-tested
/// without a network call.
///
/// Ascending + an explicit [`OPEN_ORDERS_PAGE_LIMIT`], never the vendor
/// default: `direction=asc` makes a full page's last element the oldest-so-
/// far, which is what [`TradingClient::list_open_orders`] threads through
/// `after` to walk forward through however many open orders exist. `after`
/// is `None` for the first page and `Some(<previous page's last
/// submitted_at>)` for every page after.
pub fn open_orders_query_all(after: Option<&str>) -> Vec<(&'static str, String)> {
    let mut q = vec![
        ("status", "open".to_string()),
        ("direction", "asc".to_string()),
        ("limit", OPEN_ORDERS_PAGE_LIMIT.to_string()),
    ];
    if let Some(a) = after {
        q.push(("after", a.to_string()));
    }
    q
}

/// Whether [`TradingClient::list_open_orders`] must fetch another page: true
/// iff the page that just came back was exactly full (`page_len == limit`).
/// A short page (including empty) is unambiguous proof no more orders
/// remain past it; a full page is ambiguous — it might be exactly the last
/// `limit` orders or there might be more — so the termination rule must
/// fetch again rather than guess. Pure and separated from the paging loop
/// specifically so this boundary (`==`, not `<` or `>=`) is unit-tested
/// without a network call.
pub fn should_fetch_next_page(page_len: usize, limit: u32) -> bool {
    page_len == limit as usize
}

/// Pull `submitted_at` out of one raw `GET /v2/orders` element — the cursor
/// [`open_orders_query_all`]'s `after` param needs to walk to the next page.
/// Lenient (extra vendor fields ignored, missing field ⇒ `None`): vendor
/// JSON is untrusted intermediate data, and a missing cursor is handled by
/// the caller refusing to silently truncate rather than by this function
/// guessing. Pure, so it is unit-tested without a network call.
fn extract_submitted_at(raw: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct OrderTimestamp {
        submitted_at: Option<String>,
    }
    serde_json::from_str::<OrderTimestamp>(raw)
        .ok()
        .and_then(|o| o.submitted_at)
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

/// Is an Alpaca order status one where the order is still working at the
/// broker, and therefore still capable of protecting a position?
///
/// Allow-list, not a deny-list. An unknown or missing status reads as NOT live:
/// treating an unrecognised status as live would record something that may
/// protect nothing, while treating a live order as dead only costs a duplicate
/// placement attempt that the idempotency key already handles. The asymmetry is
/// the whole point — one direction loses a stop, the other loses a retry.
/// A broker position as the protection path needs to see it: how much is HELD
/// and how much is FREE. They differ whenever an order reserves the balance —
/// which for an equity holding a live bracket is always, and is precisely why
/// `qty_available` alone cannot answer "is there a position?".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionSnapshot {
    /// Signed: negative for a short.
    pub qty: Decimal,
    /// What an order may actually size against, after reservations.
    pub qty_available: Decimal,
}

/// Parse `GET /v2/positions/{symbol}`. `None` on anything unparseable — never a
/// zero, which the caller would read as "no position".
///
/// Lenient about extra vendor fields, strict about the two it needs; a missing
/// `qty_available` falls back to `qty` (nothing reserved).
pub fn parse_position(body: &str) -> Option<PositionSnapshot> {
    #[derive(Deserialize)]
    struct Raw {
        qty: Option<String>,
        qty_available: Option<String>,
    }
    let raw: Raw = serde_json::from_str(body).ok()?;
    let qty = Decimal::from_str(raw.qty.as_deref()?).ok()?;
    let qty_available = raw
        .qty_available
        .as_deref()
        .and_then(|q| Decimal::from_str(q).ok())
        .unwrap_or(qty);
    Some(PositionSnapshot { qty, qty_available })
}

pub fn is_live_order_status(status: Option<&str>) -> bool {
    matches!(
        status,
        Some(
            "new"
                | "accepted"
                | "held"
                | "partially_filled"
                | "pending_new"
                | "accepted_for_bidding"
                | "replaced"
                | "done_for_day"
                | "calculated"
                | "stopped"
                | "suspended"
                | "pending_replace"
                | "pending_cancel"
        )
    )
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
        let sdk = alpaca_rs_client::trading::TradingClient::with_base_url(
            alpaca_rs_client::rest::Credentials::Key {
                key_id: key.clone(),
                secret_key: secret.clone(),
            },
            trading_base.trim_end_matches('/'),
        )
        .expect("alpaca-rs-client rejects only a malformed base URL, which config validates");
        Self {
            sdk,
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

    /// Submit. Paced first, then handed to the SDK.
    ///
    /// The return stays `PlacedOrder` — a broker id and nothing else — rather
    /// than leaking the SDK's `Order` outward. Callers persist the id and read
    /// everything else back from the reconcile path, which is the one place
    /// broker truth is reconciled; widening this would create a second source
    /// of it.
    pub async fn place_order(
        &self,
        body: &alpaca_rs_client::trading::requests::OrderRequest,
    ) -> Result<PlacedOrder, VendorError> {
        self.pace().await;
        let placed = self.sdk.submit_order(body).await?;
        Ok(PlacedOrder {
            broker_order_id: placed.id,
        })
    }

    /// The broker order id for one of OUR client order ids — but **only while
    /// that order is still live**. `None` on a 404, and `None` for an order
    /// that is cancelled, filled, expired or rejected.
    ///
    /// Used by the protective-stop path (R-BL9) to answer "did a previous
    /// attempt already place this?" after a failed `place_order`. It resolves
    /// by the key we minted rather than by parsing the vendor's rejection text,
    /// because that text is Alpaca's to change and a misread would either
    /// double-place a stop or abandon a live position as unprotected.
    ///
    /// The liveness filter is the load-bearing part. Alpaca keeps a
    /// `client_order_id` reserved after its order is cancelled, so this lookup
    /// will happily hand back a dead order — and the caller then records it as
    /// the thing protecting a live position. Seen exactly that way on
    /// 2026-08-04: a cancelled stop was recorded as protection and the ledger
    /// read "protected" with nothing resting at the broker. A dead order
    /// protects nothing, so it must read as absent.
    pub async fn order_id_by_client_order_id(
        &self,
        client_order_id: &str,
    ) -> Result<Option<String>, VendorError> {
        self.pace().await;
        let url = format!(
            "{}/v2/orders:by_client_order_id",
            self.trading_base.trim_end_matches('/')
        );
        let resp = self
            .auth(self.client.get(&url))
            .query(&[("client_order_id", client_order_id)])
            .send()
            .await?;
        let status = resp.status();
        let text = resp.text().await?;
        if status.as_u16() == 404 {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(VendorError::Status(status.as_u16(), text));
        }
        #[derive(Deserialize)]
        struct Found {
            id: String,
            status: Option<String>,
        }
        let found: Found =
            serde_json::from_str(&text).map_err(|e| VendorError::Parse(e.to_string()))?;
        Ok(is_live_order_status(found.status.as_deref()).then_some(found.id))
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
    /// This symbol's position, or `None` if the broker genuinely holds none
    /// (a 404). **The `None` is the point** — `position_qty_available` folds a
    /// 404 into `Decimal::ZERO`, which is indistinguishable from a live equity
    /// whose bracket has reserved every unit. Retirement (`F-7`) turns on that
    /// difference, so it must read this, never the flattened figure.
    pub async fn position_snapshot(
        &self,
        alpaca_symbol: &str,
    ) -> Result<Option<PositionSnapshot>, VendorError> {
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
            return Ok(None);
        }
        if !status.is_success() {
            return Err(VendorError::Status(status.as_u16(), text));
        }
        parse_position(&text)
            .map(Some)
            .ok_or_else(|| VendorError::Parse(format!("unparseable position body: {text}")))
    }

    /// How much of this symbol an order may size against. A 404 and a fully
    /// reserved balance both read `0` here — callers that must tell those apart
    /// use [`TradingClient::position_snapshot`].
    pub async fn position_qty_available(
        &self,
        alpaca_symbol: &str,
    ) -> Result<Decimal, VendorError> {
        Ok(self
            .position_snapshot(alpaca_symbol)
            .await?
            .map(|p| p.qty_available)
            .unwrap_or(Decimal::ZERO))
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
    /// One page of account activities, newest first.
    ///
    /// `page_size` is hard-coded rather than a parameter because the vendor
    /// caps it at 100 and answers a larger value with an error OBJECT where a
    /// list is expected — which deserializes into a confusing "invalid type"
    /// parse error rather than an obvious rejection. Observed 2026-08-06.
    pub async fn list_activities(
        &self,
        activity_type: &str,
        after_rfc3339: &str,
        page_token: Option<&str>,
    ) -> Result<Vec<Box<RawValue>>, VendorError> {
        self.pace().await;
        let url = format!(
            "{}/v2/account/activities",
            self.trading_base.trim_end_matches('/')
        );
        let mut q: Vec<(&str, String)> = vec![
            ("activity_types", activity_type.to_string()),
            ("after", after_rfc3339.to_string()),
            ("page_size", "100".to_string()),
        ];
        if let Some(t) = page_token {
            q.push(("page_token", t.to_string()));
        }
        let resp = self.auth(self.client.get(&url)).query(&q).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(VendorError::Status(status.as_u16(), text));
        }
        serde_json::from_str(&text).map_err(|e| VendorError::Parse(e.to_string()))
    }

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

    /// Every order for one symbol that could still be live, for the protection
    /// sweep. See [`live_orders_query`] for why this is `status=all` and not a
    /// reuse of [`TradingClient::list_open_orders_for_symbol`].
    pub async fn list_live_orders_for_symbol(
        &self,
        alpaca_symbol: &str,
    ) -> Result<Vec<Box<RawValue>>, VendorError> {
        self.pace().await;
        let url = format!("{}/v2/orders", self.trading_base.trim_end_matches('/'));
        let resp = self
            .auth(self.client.get(&url))
            .query(&live_orders_query(alpaca_symbol))
            .send()
            .await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(VendorError::Status(status.as_u16(), text));
        }
        serde_json::from_str(&text).map_err(|e| VendorError::Parse(e.to_string()))
    }

    /// Every OPEN broker order, account-wide (no symbol filter), PAGED so a
    /// book above Alpaca's default 50-row page cannot silently drop orders.
    /// Backs the panic sweep's mop-up (`admin::panic`), which must list first
    /// and filter out its own just-submitted closes and any instrument's
    /// orders flagged as still naked at the broker (`admin::panic::
    /// naked_broker_positions`) BEFORE cancelling anything — see
    /// `cancel_scope::ids_to_mop_up`. Deliberately not `cancel_all_orders`
    /// (`DELETE /v2/orders`): that endpoint cannot express "cancel everything
    /// except these ids/symbols", which is exactly what the mop-up needs.
    ///
    /// Pages forward via `after=<last page's submitted_at>` (ascending) until
    /// a short page is returned ([`should_fetch_next_page`]) — see
    /// [`open_orders_query_all`]'s doc for why a bare, unpaged call silently
    /// truncates at 50. If a page comes back exactly full but its last
    /// element carries no `submitted_at` to page from, this returns `Err`
    /// rather than silently returning a partial list: an ambiguous listing
    /// here is exactly the failure mode this paging exists to close, so it
    /// must fail loud, not quiet. Same if paging runs past
    /// [`MAX_OPEN_ORDERS_PAGES`] without a short page — a cursor that never
    /// advances is a bug, not a large book, and must not spin forever.
    pub async fn list_open_orders(&self) -> Result<Vec<Box<RawValue>>, VendorError> {
        let mut all_orders = Vec::new();
        let mut after: Option<String> = None;
        for _ in 0..MAX_OPEN_ORDERS_PAGES {
            self.pace().await;
            let url = format!("{}/v2/orders", self.trading_base.trim_end_matches('/'));
            let resp = self
                .auth(self.client.get(&url))
                .query(&open_orders_query_all(after.as_deref()))
                .send()
                .await?;
            let status = resp.status();
            let text = resp.text().await?;
            if !status.is_success() {
                return Err(VendorError::Status(status.as_u16(), text));
            }
            let page: Vec<Box<RawValue>> =
                serde_json::from_str(&text).map_err(|e| VendorError::Parse(e.to_string()))?;
            let page_len = page.len();
            let next_cursor = page.last().and_then(|raw| extract_submitted_at(raw.get()));
            all_orders.extend(page);
            if !should_fetch_next_page(page_len, OPEN_ORDERS_PAGE_LIMIT) {
                return Ok(all_orders);
            }
            match next_cursor {
                Some(ts) => after = Some(ts),
                None => {
                    return Err(VendorError::Parse(format!(
                        "list_open_orders: page came back full ({page_len} orders) but its \
                         last element had no submitted_at to page from -- refusing to return \
                         a possibly-truncated open-orders listing"
                    )));
                }
            }
        }
        Err(VendorError::Parse(format!(
            "list_open_orders: exceeded {MAX_OPEN_ORDERS_PAGES} pages without a short page -- \
             the paging cursor may not be advancing; refusing to return a possibly-truncated \
             open-orders listing"
        )))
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
    /// the vendor JSON **verbatim, undecoded** (`RawValue`).
    ///
    /// The `equity`/`profit_loss` series are display-only chart geometry and an
    /// f64 would be fine for them. `base_value` is not: it is a dollar figure a
    /// caller subtracts from live equity to show account P&L, and decoding this
    /// body into `serde_json::Value` would round it through f64 *here*
    /// (`Value::Number` is an f64) before any consumer could parse it as a
    /// decimal — destroying the choice rather than deferring it. Handing back
    /// the raw token leaves the decode to the consumer, which is what the
    /// "money is never a float" rule actually requires of a passthrough.
    ///
    /// RateGate-paced like every other outbound call.
    pub async fn get_portfolio_history(
        &self,
        period: Option<&str>,
        timeframe: Option<&str>,
    ) -> Result<Box<RawValue>, VendorError> {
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
        let q = open_orders_query_all(None);
        assert!(q.contains(&("status", "open".to_string())));
        assert!(
            !q.iter().any(|(k, _)| *k == "symbols"),
            "the account-wide mop-up query must not filter by symbol -- \
             filtering happens locally in cancel_scope::ids_to_mop_up: {q:?}"
        );
    }

    #[test]
    fn open_orders_query_all_sets_an_explicit_limit_and_ascending_direction() {
        // Finding 1: an unset limit defaults to Alpaca's limit=50,
        // direction=desc, which silently drops the OLDEST open orders on any
        // book above 50 -- exactly the stale resting entry the mop-up exists
        // to catch. The query must always pin both explicitly.
        let q = open_orders_query_all(None);
        assert!(q.contains(&("direction", "asc".to_string())));
        assert!(q.contains(&("limit", OPEN_ORDERS_PAGE_LIMIT.to_string())));
        assert!(
            !q.iter().any(|(k, _)| *k == "after"),
            "first page must not send an after cursor: {q:?}"
        );
    }

    #[test]
    fn open_orders_query_all_threads_the_after_cursor_for_later_pages() {
        let q = open_orders_query_all(Some("2026-07-28T09:30:00Z"));
        assert!(q.contains(&("after", "2026-07-28T09:30:00Z".to_string())));
    }

    #[test]
    fn should_fetch_next_page_is_true_only_when_the_page_came_back_exactly_full() {
        // The termination rule's whole job is this boundary: a full page is
        // ambiguous (there might be more), a short one is proof there isn't.
        assert!(should_fetch_next_page(500, 500));
        assert!(!should_fetch_next_page(499, 500));
        assert!(!should_fetch_next_page(0, 500));
        assert!(!should_fetch_next_page(1, 500));
    }

    #[test]
    fn extract_submitted_at_reads_the_field_and_ignores_extras() {
        assert_eq!(
            extract_submitted_at(
                r#"{"id":"o1","symbol":"AAPL","submitted_at":"2026-07-28T09:30:00Z"}"#
            ),
            Some("2026-07-28T09:30:00Z".to_string())
        );
    }

    #[test]
    fn extract_submitted_at_is_none_when_missing_or_malformed() {
        assert_eq!(extract_submitted_at(r#"{"id":"o1"}"#), None);
        assert_eq!(extract_submitted_at("not json"), None);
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

    #[tokio::test]
    async fn list_open_orders_pages_past_the_default_alpaca_limit_via_after_cursor() {
        // Finding 1, end to end: a book above Alpaca's unset default of 50
        // must not be silently truncated. This drives the server to return a
        // page that comes back EXACTLY full (OPEN_ORDERS_PAGE_LIMIT), which
        // must trigger a second request carrying `after` = the first page's
        // last submitted_at, rather than stopping after page one.
        use axum::{routing::get, Json, Router};
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};

        let limit = OPEN_ORDERS_PAGE_LIMIT as usize;
        let full_page: Vec<serde_json::Value> = (0..limit)
            .map(|i| {
                serde_json::json!({
                    "id": format!("order-{i}"),
                    "symbol": "AAPL",
                    "status": "new",
                    "submitted_at": format!("2026-07-28T09:{:02}:{:02}Z", (i / 60) % 60, i % 60),
                })
            })
            .collect();
        let last_submitted_at = full_page
            .last()
            .unwrap()
            .get("submitted_at")
            .unwrap()
            .as_str()
            .unwrap()
            .to_string();

        let requests: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let requests_captured = requests.clone();
        let full_page_captured = full_page.clone();

        let app = Router::new().route(
            "/v2/orders",
            get(
                move |axum::extract::Query(params): axum::extract::Query<
                    HashMap<String, String>,
                >| {
                    let requests = requests_captured.clone();
                    let full_page = full_page_captured.clone();
                    async move {
                        assert_eq!(params.get("status").map(String::as_str), Some("open"));
                        assert_eq!(params.get("direction").map(String::as_str), Some("asc"));
                        assert_eq!(
                            params.get("limit").map(String::as_str),
                            Some(OPEN_ORDERS_PAGE_LIMIT.to_string()).as_deref()
                        );
                        requests.lock().unwrap().push(params.get("after").cloned());
                        if params.contains_key("after") {
                            Json(serde_json::json!([
                                { "id": "order-last", "symbol": "AAPL", "status": "new",
                                  "submitted_at": "2026-07-28T23:59:59Z" }
                            ]))
                        } else {
                            Json(serde_json::Value::Array(full_page))
                        }
                    }
                },
            ),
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

        let orders = client.list_open_orders().await.unwrap();
        assert_eq!(
            orders.len(),
            limit + 1,
            "a full first page must trigger a second request rather than stopping at the \
             vendor default page size -- this is Finding 1's regression"
        );

        let reqs = requests.lock().unwrap();
        assert_eq!(reqs.len(), 2, "exactly two pages: one full, one short");
        assert_eq!(
            reqs[0], None,
            "the first page must not send an after cursor"
        );
        assert_eq!(
            reqs[1].as_deref(),
            Some(last_submitted_at.as_str()),
            "the second page's after cursor must be the first page's last submitted_at"
        );
    }

    #[tokio::test]
    async fn list_open_orders_stops_at_a_short_page_without_a_second_request() {
        use axum::{routing::get, Json, Router};
        use std::sync::{Arc, Mutex};

        let request_count = Arc::new(Mutex::new(0usize));
        let request_count_captured = request_count.clone();

        let app = Router::new().route(
            "/v2/orders",
            get(move || {
                let request_count = request_count_captured.clone();
                async move {
                    *request_count.lock().unwrap() += 1;
                    Json(serde_json::json!([
                        { "id": "order-1", "symbol": "AAPL", "status": "new",
                          "submitted_at": "2026-07-28T09:30:00Z" }
                    ]))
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

        let orders = client.list_open_orders().await.unwrap();
        assert_eq!(orders.len(), 1);
        assert_eq!(
            *request_count.lock().unwrap(),
            1,
            "a short page is proof there is nothing more to fetch"
        );
    }
}

#[cfg(test)]
mod live_status_tests {
    use super::{is_live_order_status, parse_position};
    use rust_decimal::Decimal;

    /// A dead order protects nothing, so it must read as absent. This is the
    /// check that stops `order_id_by_client_order_id` handing a CANCELLED stop
    /// back to be recorded as protection -- observed live 2026-08-04, where the
    /// ledger then read "protected" with nothing resting at the broker.
    #[test]
    fn a_dead_order_is_not_live() {
        for dead in ["canceled", "cancelled", "filled", "expired", "rejected"] {
            assert!(!is_live_order_status(Some(dead)), "{dead} must not be live");
        }
    }

    #[test]
    fn a_working_order_is_live() {
        for live in ["new", "accepted", "held", "partially_filled", "pending_new"] {
            assert!(is_live_order_status(Some(live)), "{live} must be live");
        }
    }

    /// Allow-list, not deny-list: an unknown or missing status reads as NOT
    /// live. Treating an unrecognized status as live would record something
    /// that may protect nothing; treating a live order as dead costs only a
    /// duplicate placement attempt the idempotency key already absorbs.
    #[test]
    fn an_unknown_or_missing_status_is_not_live() {
        assert!(!is_live_order_status(None));
        assert!(!is_live_order_status(Some("")));
        assert!(!is_live_order_status(Some("some_future_alpaca_status")));
    }
    /// `F-7`: an equity holding a live bracket reports `qty_available: "0"`
    /// while very much holding a position. A CLOSED position 404s. Both used to
    /// arrive as `Decimal::ZERO` through `position_qty_available`, which is why
    /// retirement needs a primitive that can tell them apart -- retiring a
    /// bracket-guarded equity would delete the sweep's only record of the
    /// position that bracket is about to stop guarding.
    #[test]
    fn a_reserved_position_is_not_an_absent_one() {
        let reserved = parse_position(r#"{"qty":"9","qty_available":"0"}"#).unwrap();
        assert_eq!(reserved.qty, Decimal::from(9), "the position is still held");
        assert_eq!(
            reserved.qty_available,
            Decimal::ZERO,
            "and every unit of it is reserved by the resting bracket"
        );
    }

    /// A short reports a negative quantity; the magnitude is what is exposed.
    #[test]
    fn a_short_position_keeps_its_sign() {
        let short = parse_position(r#"{"qty":"-9","qty_available":"-9"}"#).unwrap();
        assert_eq!(short.qty, Decimal::from(-9));
    }

    /// A body that does not parse yields `None` rather than a zero that would
    /// read as "no position".
    #[test]
    fn an_unparseable_position_body_is_not_a_zero_position() {
        assert!(parse_position("not json").is_none());
    }
    /// The protection read must NOT reuse the cancel path's `status=open`:
    /// Alpaca excludes `held` from it, which is the status a bracket's stop leg
    /// carries while its take-profit rests.
    #[test]
    fn the_protection_read_asks_for_all_statuses_not_just_open() {
        let q = super::live_orders_query("SOXL");
        let m: std::collections::HashMap<_, _> = q.into_iter().collect();
        assert_eq!(
            m.get("status").map(String::as_str),
            Some("all"),
            "status=open hides the held stop leg and reads a guarded position as naked"
        );
        assert_eq!(m.get("symbols").map(String::as_str), Some("SOXL"));
        // The cancel path is deliberately NOT widened -- different question.
        let c: std::collections::HashMap<_, _> =
            super::open_orders_query("SOXL").into_iter().collect();
        assert_eq!(c.get("status").map(String::as_str), Some("open"));
    }
}
