//! The Alpaca trading REST client — the ONLY place `core-api` calls the broker.
//! Every outbound call is `RateGate`-paced (paper ≈ 200 req/min; an SDK
//! 429-retry hang is worse than waiting for a slot). Mirrors the auth/pacing of
//! `feed-handlers::backfill`.

use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::value::RawValue;
use std::time::Duration;
use thiserror::Error;
use tokio::sync::Mutex;

use common::rate::RateGate;
use common::session::UsSessionPhase;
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
    /// Alpaca's wire token (`us_equity`, `crypto`). It is what lets an equity
    /// outside `instruments.yaml` resolve to its synthetic `SYM.US` id
    /// (DECISIONS 20) instead of being dropped from the account view.
    #[serde(default)]
    pub asset_class: Option<String>,
}

/// What the broker says one position is worth (gap #25), beside the
/// [`BrokerPosition`] every order-path consumer reads. Kept apart so those
/// consumers (panic, reconcile, protection) are untouched by it.
///
/// Every field is the broker's own figure at its own last price, `None` when
/// the broker omits it. Nothing here is recomputed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BrokerPositionValuation {
    /// The broker's token: `long`, `short`, or a newer one.
    pub side: Option<String>,
    pub market_value: Option<Decimal>,
    pub cost_basis: Option<Decimal>,
    pub unrealized_pl: Option<Decimal>,
    /// A fraction of cost basis (`0.0005` is 0.05%).
    pub unrealized_plpc: Option<Decimal>,
    pub current_price: Option<Decimal>,
}

impl From<&alpaca_rs_client::trading::models::Position> for BrokerPositionValuation {
    fn from(p: &alpaca_rs_client::trading::models::Position) -> Self {
        Self {
            side: serde_json::to_value(&p.side)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string)),
            market_value: p.market_value,
            cost_basis: p.cost_basis,
            unrealized_pl: p.unrealized_pl,
            unrealized_plpc: p.unrealized_plpc,
            current_price: p.current_price,
        }
    }
}

/// The order path's view of one SDK position.
pub fn broker_position(p: &alpaca_rs_client::trading::models::Position) -> BrokerPosition {
    BrokerPosition {
        symbol: p.symbol.clone(),
        // Kept as strings on this boundary type: bot-runtime's EvalCtx
        // parses them, and re-formatting a Decimal here would be a
        // second place money changes representation.
        qty: p.qty.to_string(),
        avg_entry_price: p.avg_entry_price.to_string(),
        asset_class: serde_json::to_value(&p.asset_class)
            .ok()
            .and_then(|v| v.as_str().map(str::to_ascii_lowercase)),
    }
}

/// The exchanges at a latest quote's bid and ask, as Alpaca codes them (`"V"`
/// is IEX), and whether the pinned feed was refused for it. Display and
/// health only: the risk check reads the [`crate::risk::context::Touch`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuoteMeta {
    pub bid_exchange: Option<String>,
    pub ask_exchange: Option<String>,
    /// The pinned feed was refused and this quote is the account default's
    /// (see [`TradingClient::latest_quote_detailed`]).
    pub pinned_feed_refused: bool,
}

/// One session's daily bar, oldest-first in [`TradingClient::daily_bars`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DailyBar {
    /// The session's Eastern date, as days from the common era
    /// ([`common::session::us_session_date`] of the bar's timestamp).
    pub session_date: i32,
    pub ohlc: trade_idea::levels::Ohlc,
}

/// Alpaca's daily bars, oldest first, each on its Eastern session date. A bar
/// whose timestamp cannot be placed is dropped rather than guessed.
pub fn daily_bars_from(bars: &[alpaca_rs_client::data::Bar]) -> Vec<DailyBar> {
    let mut out: Vec<DailyBar> = bars
        .iter()
        .filter_map(|b| {
            let ts_ns = b.timestamp.timestamp_nanos_opt()?;
            Some(DailyBar {
                session_date: common::session::us_session_date(ts_ns)?,
                ohlc: trade_idea::levels::Ohlc {
                    high: b.high,
                    low: b.low,
                    close: b.close,
                },
            })
        })
        .collect();
    out.sort_by_key(|b| b.session_date);
    out.dedup_by_key(|b| b.session_date);
    out
}

/// Calendar days that hold `sessions` trading sessions, with room for
/// weekends and holidays. The rule idea-scout's Alpaca source uses
/// (`context_sources::alpaca::bars_window`), so both read the same window.
pub fn daily_bars_window_days(sessions: u32) -> i64 {
    i64::from(sessions) * 3 / 2 + 15
}

/// An HTTP status that refuses a pinned quote feed rather than the request:
/// a 4xx, except "no such symbol" (404) and "slow down" (429). Alpaca answers
/// an unentitled `feed=sip` with 403 "subscription does not permit querying
/// recent SIP data".
fn refuses_feed(status: u16) -> bool {
    (400..500).contains(&status) && status != 404 && status != 429
}

/// `ALPACA_QUOTE_FEED`: `sip` or `iex`; empty means the account's default.
/// `delayed_sip` is refused, because a quote 15 minutes old fails the risk
/// check's 30 s freshness gate on every order. Anything else is refused too,
/// so a typo fails boot instead of quietly changing the tape.
pub fn parse_equity_quote_feed(
    raw: &str,
) -> Result<Option<alpaca_rs_client::data::DataFeed>, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" => Ok(None),
        "sip" => Ok(Some(alpaca_rs_client::data::DataFeed::Sip)),
        "iex" => Ok(Some(alpaca_rs_client::data::DataFeed::Iex)),
        "delayed_sip" => Err(
            "ALPACA_QUOTE_FEED=delayed_sip is refused: a 15-minute-old quote fails the 30 s freshness gate on every order"
                .into(),
        ),
        other => Err(format!(
            "ALPACA_QUOTE_FEED={other:?} is not a supported quote feed (sip, iex, or unset for the account default)"
        )),
    }
}

/// [`parse_equity_quote_feed`] of the environment.
pub fn equity_quote_feed_from_env() -> Result<Option<alpaca_rs_client::data::DataFeed>, String> {
    parse_equity_quote_feed(&std::env::var("ALPACA_QUOTE_FEED").unwrap_or_default())
}

/// The two `GET /v2/account` fields the daily-loss/max-drawdown kill switches
/// need: `equity` (current) and `last_equity` (prior market close — the
/// intraday kill-switch baseline).
#[derive(Debug, Clone, Deserialize)]
pub struct BrokerAccount {
    pub equity: String,
    pub last_equity: String,
}

/// What `GET /account/summary` shows the operator: whether the account can
/// trade at all, and what it can spend (gap #24). Account-level broker facts
/// (principle 9). Built from the SDK's typed account, which stays behind
/// `TradingClient`. `pattern_day_trader` and `daytrade_count` are `None`
/// whenever the broker omits them, which it has done since the 2026 PDT-rule
/// sunset: `None` never means "not flagged".
#[derive(Debug, Clone, PartialEq)]
pub struct BrokerAccountSummary {
    pub status: String,
    pub crypto_status: Option<String>,
    pub currency: Option<String>,
    pub equity: Decimal,
    pub last_equity: Decimal,
    pub cash: Decimal,
    pub buying_power: Decimal,
    pub regt_buying_power: Option<Decimal>,
    pub daytrading_buying_power: Option<Decimal>,
    pub non_marginable_buying_power: Option<Decimal>,
    pub multiplier: String,
    pub shorting_enabled: bool,
    pub pattern_day_trader: Option<bool>,
    pub daytrade_count: Option<i64>,
    pub trading_blocked: bool,
    pub account_blocked: bool,
    pub transfers_blocked: bool,
    pub trade_suspended_by_user: bool,
}

impl From<alpaca_rs_client::trading::models::Account> for BrokerAccountSummary {
    fn from(a: alpaca_rs_client::trading::models::Account) -> Self {
        Self {
            status: a.status,
            crypto_status: a.crypto_status,
            currency: a.currency,
            equity: a.equity,
            last_equity: a.last_equity,
            cash: a.cash,
            buying_power: a.buying_power,
            regt_buying_power: a.regt_buying_power,
            daytrading_buying_power: a.daytrading_buying_power,
            non_marginable_buying_power: a.non_marginable_buying_power,
            multiplier: a.multiplier,
            shorting_enabled: a.shorting_enabled,
            pattern_day_trader: a.pattern_day_trader,
            daytrade_count: a.daytrade_count,
            trading_blocked: a.trading_blocked,
            account_blocked: a.account_blocked,
            transfers_blocked: a.transfers_blocked,
            trade_suspended_by_user: a.trade_suspended_by_user,
        }
    }
}

/// One broker order's status and filled quantity, as wire strings.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct OrderStatusRef {
    pub status: Option<String>,
    pub filled_qty: Option<String>,
}

/// A broker order found by our client order id: its broker id and wire status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokerOrderRef {
    pub id: String,
    pub status: Option<String>,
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
///
/// It bounds the hand-rolled calls and, via `HttpOptions`, every SDK call too
/// (alpaca-rs-client 0.4.1; before that the SDK's own client had no timeout,
/// #77). It is PER ATTEMPT for SDK calls: the SDK retries a timeout, so one
/// wedged call can take roughly three timeouts plus its 1s + 2s backoff.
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
    /// The market-data clients. Separate from `sdk` because Alpaca serves data
    /// from a different host, and equities/crypto from different paths — the
    /// split `quote_url` used to encode by hand.
    stock_data: alpaca_rs_client::data::stock::StockHistoricalDataClient,
    crypto_data: alpaca_rs_client::data::crypto::CryptoHistoricalDataClient,
    client: reqwest::Client,
    trading_base: String,
    key: String,
    secret: String,
    gate: Mutex<RateGate>,
    /// The broker's NYSE clock from `/v3/clock`, held until its own
    /// `phase_until`. One cache serves the order path's routing and the
    /// shell's session chip, so the chip shows the phase routing uses. See
    /// [`TradingClient::session_clock`].
    session: std::sync::Mutex<Option<BrokerSessionClock>>,
    /// The broker's market calendar (`/v2/calendar`), read once per New York
    /// day for a window around it: (the day it was read, its days). See
    /// [`TradingClient::market_calendar`].
    calendar: std::sync::Mutex<Option<(chrono::NaiveDate, Vec<contracts::watch::MarketDay>)>>,
    /// Bumped by every call that can change the broker's open orders --
    /// placement and every cancel -- whatever it returns (an error can follow
    /// a mutation the broker made). The open-orders cache behind
    /// `GET /orders/working` never serves a list read before the latest bump
    /// (`submit::open_orders_cache`, #154). On the client rather than at each
    /// caller, so no path -- order submission, Close, panic, the protection
    /// sweep -- can place or cancel without invalidating it.
    mutations: std::sync::atomic::AtomicU64,
    /// The tape every equity latest-quote read asks for (`ALPACA_QUOTE_FEED`).
    /// `None` leaves it to the account's default, as before the setting
    /// existed. The risk check, the protective sweep, the extended-hours close
    /// and the ticket's quote strip all read through [`Self::latest_quote`], so
    /// they move together.
    equity_quote_feed: Option<alpaca_rs_client::data::DataFeed>,
    /// When the pinned feed was last refused and the account default answered
    /// instead (unix ns; 0 = never). Read by the risk-health probe.
    quote_feed_refused_at_ns: std::sync::atomic::AtomicI64,
}

/// Map the broker's market phase onto the US equity session. `None` for a phase
/// with no US equity meaning (`lunch`) or one added after this SDK version.
pub fn session_phase_from_broker(
    phase: &alpaca_rs_client::trading::enums::MarketPhase,
) -> Option<UsSessionPhase> {
    use alpaca_rs_client::trading::enums::MarketPhase;
    match phase {
        MarketPhase::Closed => Some(UsSessionPhase::Closed),
        MarketPhase::Pre => Some(UsSessionPhase::PreMarket),
        MarketPhase::Core => Some(UsSessionPhase::Regular),
        MarketPhase::Post => Some(UsSessionPhase::AfterHours),
        _ => None,
    }
}

/// The broker's session clock for NYSE (`GET /v3/clock`), as core-api holds
/// it. Times are Unix nanoseconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokerSessionClock {
    /// The US equity phase, or `None` for a broker phase with no US equity
    /// meaning (`lunch`, or one added after this SDK).
    pub phase: Option<UsSessionPhase>,
    /// The broker's own token: `pre`, `core`, `post`, `closed`, or another.
    pub broker_phase: String,
    /// When this phase ends. On a half day `post` ends at 17:00 ET, not 20:00.
    pub phase_until_ns: i64,
    /// False on a weekend or a holiday.
    pub is_market_day: bool,
    pub next_open_ns: i64,
    pub next_close_ns: i64,
    /// The broker's own time when it answered.
    pub broker_ts_ns: i64,
}

/// Map one `/v3/clock` market entry. `None` when a time is out of range.
pub fn session_clock_from_broker(
    c: &alpaca_rs_client::trading::models::ClockV3,
) -> Option<BrokerSessionClock> {
    Some(BrokerSessionClock {
        phase: session_phase_from_broker(&c.phase),
        broker_phase: c.phase.as_str().to_string(),
        phase_until_ns: c.phase_until.timestamp_nanos_opt()?,
        is_market_day: c.is_market_day,
        next_open_ns: c.next_market_open.timestamp_nanos_opt()?,
        next_close_ns: c.next_market_close.timestamp_nanos_opt()?,
        broker_ts_ns: c.timestamp.timestamp_nanos_opt()?,
    })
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

/// Build a snapshot from the broker's already-typed position figures.
///
/// Pure, so the one rule worth protecting is testable without HTTP: a missing
/// `qty_available` means NOTHING IS RESERVED and falls back to `qty`. Falling
/// back to zero instead would read as "cannot size against this" for a
/// perfectly free position.
///
/// Note this deliberately says nothing about a 404 — `position_snapshot`
/// returns `Option` for that, because a 404 and a fully-reserved balance are
/// different facts and `F-7` turns on the difference.
pub fn position_snapshot_from(qty: Decimal, qty_available: Option<Decimal>) -> PositionSnapshot {
    PositionSnapshot {
        qty,
        qty_available: qty_available.unwrap_or(qty),
    }
}

/// One element of Alpaca's MULTI-STATUS `DELETE /v2/orders` array.
///
/// Pure for the same reason: the overall 200 says nothing about whether any
/// individual cancel worked, so success is per element and must stay so.
pub fn cancel_outcome_from(id: Option<String>, status: Option<u16>) -> CancelOutcome {
    CancelOutcome {
        broker_order_id: id.unwrap_or_else(|| "unknown".to_string()),
        success: status.is_some_and(|c| (200..300).contains(&c)),
        http_status: status
            .map(|c| c.to_string())
            .unwrap_or_else(|| "null".to_string()),
    }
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

impl TradingClient {
    pub fn new(
        trading_base: String,
        // Market-data host. No longer stored on the struct — the two SDK data
        // clients are built from it here and own it from then on.
        data_base: String,
        key: String,
        secret: String,
        min_interval: Duration,
        timeout: Duration,
        connect_timeout: Duration,
    ) -> Self {
        // #77: the SDK's REST clients take the same bounds as the hand-rolled
        // `client` below. Before alpaca-rs-client 0.4.1 they built a bare
        // `reqwest::Client::new()` -- no timeout, not replaceable -- so every
        // SDK call (order placement included) could hang forever. Per attempt:
        // the SDK retries transient failures, timeouts included.
        let http = alpaca_rs_client::rest::HttpOptions::default()
            .timeout(Some(timeout))
            .connect_timeout(Some(connect_timeout));
        let sdk = alpaca_rs_client::trading::TradingClient::with_base_url(
            alpaca_rs_client::rest::Credentials::Key {
                key_id: key.clone(),
                secret_key: secret.clone(),
            },
            trading_base.trim_end_matches('/'),
        )
        .and_then(|c| c.with_http_options(http.clone()))
        .expect("alpaca-rs-client rejects only a malformed base URL, which config validates");
        let data_creds = alpaca_rs_client::rest::Credentials::Key {
            key_id: key.clone(),
            secret_key: secret.clone(),
        };
        let stock_data = alpaca_rs_client::data::stock::StockHistoricalDataClient::with_base_url(
            data_creds.clone(),
            data_base.trim_end_matches('/'),
        )
        .and_then(|c| c.with_http_options(http.clone()))
        .expect("alpaca-rs-client rejects only a malformed base URL, which config validates");
        let crypto_data =
            alpaca_rs_client::data::crypto::CryptoHistoricalDataClient::with_base_url(
                data_creds,
                // US feed: the only crypto feed Alpaca serves, and the one
                // `quote_url` hard-coded into its `/v1beta3/crypto/us/` path.
                alpaca_rs_client::data::enums::CryptoFeed::Us,
                data_base.trim_end_matches('/'),
            )
            .and_then(|c| c.with_http_options(http))
            .expect("alpaca-rs-client rejects only a malformed base URL, which config validates");
        Self {
            sdk,
            stock_data,
            crypto_data,
            client: reqwest::Client::builder()
                .timeout(timeout)
                .connect_timeout(connect_timeout)
                .build()
                .expect("reqwest::Client::builder with only timeouts set never fails"),
            trading_base,
            key,
            secret,
            gate: Mutex::new(RateGate::new(min_interval)),
            session: std::sync::Mutex::new(None),
            calendar: std::sync::Mutex::new(None),
            equity_quote_feed: None,
            quote_feed_refused_at_ns: std::sync::atomic::AtomicI64::new(0),
            mutations: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// How many open-order mutations this client has made, see `mutations`.
    pub fn mutation_generation(&self) -> u64 {
        self.mutations.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn record_mutation(&self) {
        self.mutations
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// The broker's NYSE session clock right now (#93, gap #23).
    ///
    /// Cached until the clock's own `phase_until`, and no later than the end
    /// of the New York date the broker answered on. So this costs one paced
    /// broker call per phase change plus one per date, shared by every reader:
    /// the order path's routing ([`Self::us_session_phase`]) and
    /// `GET /market/session`. The date bound exists for `is_market_day`, a fact
    /// about one date: a closed phase runs across nights, weekends and
    /// holidays, and serving Wednesday evening's answer on Thanksgiving would
    /// call the holiday a market day. A phase this code does not model
    /// (`lunch`, or a new one) is cached too, with `phase: None`; routing then
    /// falls back as before, without a broker call on every order. An error is
    /// never cached. `None` when the broker cannot say.
    /// The session days from `start` to `end`, from the broker's calendar.
    ///
    /// Read once per New York day, for 15 days back to 60 ahead; a range
    /// outside that is read directly. `None` when the broker cannot answer:
    /// then no caller may assume a holiday or a full day.
    pub async fn market_calendar(
        &self,
        now_ns: i64,
        start: chrono::NaiveDate,
        end: chrono::NaiveDate,
    ) -> Option<Vec<contracts::watch::MarketDay>> {
        let today = chrono::DateTime::from_timestamp_nanos(now_ns)
            .with_timezone(&chrono_tz::America::New_York)
            .date_naive();
        let (lo, hi) = (
            today - chrono::Duration::days(15),
            today + chrono::Duration::days(60),
        );
        let within = |days: &[contracts::watch::MarketDay]| {
            days.iter()
                .filter(|d| {
                    chrono::NaiveDate::parse_from_str(&d.date, "%Y-%m-%d")
                        .is_ok_and(|x| x >= start && x <= end)
                })
                .cloned()
                .collect::<Vec<_>>()
        };
        let cover = start >= lo && end <= hi;
        if cover {
            if let Some((day, days)) = self
                .calendar
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .as_ref()
            {
                if *day == today {
                    return Some(within(days));
                }
            }
        }
        let (from, to) = if cover { (lo, hi) } else { (start, end) };
        self.pace().await;
        let days = match self
            .sdk
            .get_calendar(&alpaca_rs_client::trading::requests::CalendarRequest {
                start: Some(from),
                end: Some(to),
            })
            .await
        {
            Ok(days) => days
                .into_iter()
                .map(|d| contracts::watch::MarketDay {
                    date: d.date.to_string(),
                    open: d.open,
                    close: d.close,
                })
                .collect::<Vec<_>>(),
            Err(e) => {
                tracing::warn!(error = %e, "broker market calendar unavailable");
                return None;
            }
        };
        if cover {
            *self.calendar.lock().unwrap_or_else(|p| p.into_inner()) = Some((today, days.clone()));
        }
        Some(within(&days))
    }

    pub async fn session_clock(&self, now_ns: i64) -> Option<BrokerSessionClock> {
        if let Some(c) = self
            .session
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            let same_date = common::session::us_session_date(now_ns)
                == common::session::us_session_date(c.broker_ts_ns);
            if now_ns < c.phase_until_ns && same_date {
                return Some(c.clone());
            }
        }
        self.pace().await;
        let clock = match self
            .sdk
            .get_clock_v3(&[alpaca_rs_client::trading::enums::Market::NYSE])
            .await
        {
            Ok(resp) => resp.clocks.into_iter().next(),
            Err(e) => {
                tracing::warn!(error = %e, "broker session clock unavailable");
                return None;
            }
        };
        let Some(c) = clock.as_ref().and_then(session_clock_from_broker) else {
            tracing::warn!("broker session clock unavailable: no usable NYSE clock in the answer");
            return None;
        };
        *self.session.lock().unwrap_or_else(|p| p.into_inner()) = Some(c.clone());
        Some(c)
    }

    /// The US equity session phase right now, as the BROKER sees it (#93).
    ///
    /// `common::session` hard-codes 04:00/09:30/16:00/20:00 Eastern on every
    /// weekday. The venue does not: on a half day (2025-11-28) `/v3/clock`
    /// reports `post` at 13:30 ET until 17:00, and on a holiday `closed` all
    /// day. The live order path must route by the venue's session, not the
    /// usual one — a Close at 14:00 on a half day judged "regular" goes out as
    /// a market order the broker holds until the next session.
    ///
    /// Read from [`Self::session_clock`]'s cache. `None` when the broker cannot
    /// say (unreachable, or a phase this code does not model, e.g. `lunch`);
    /// the caller falls back to the fixed windows and counts it.
    pub async fn us_session_phase(&self, now_ns: i64) -> Option<UsSessionPhase> {
        self.session_clock(now_ns).await.and_then(|c| c.phase)
    }

    /// [`Self::us_session_phase`], or the fixed windows -- counted in
    /// `session_phase_fallback_total` -- when the broker cannot say. Every
    /// caller that must decide SOMETHING routes through here, so none of them
    /// can forget the fallback or its counter.
    pub async fn us_session_phase_or_fixed(&self, now_ns: i64) -> UsSessionPhase {
        match self.us_session_phase(now_ns).await {
            Some(phase) => phase,
            None => {
                metrics::counter!("session_phase_fallback_total").increment(1);
                common::session::us_session_phase(now_ns)
            }
        }
    }

    /// A 404 means "the broker genuinely holds/knows nothing", which is a
    /// VALUE here, not an error. Every other failure stays an error — folding
    /// them together is how a transient outage starts reading as "no position".
    fn not_found_is_none<T>(
        r: Result<T, alpaca_rs_client::Error>,
    ) -> Result<Option<T>, VendorError> {
        match r {
            Ok(v) => Ok(Some(v)),
            Err(alpaca_rs_client::Error::Api { status: 404, .. }) => Ok(None),
            Err(e) => Err(e.into()),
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
        let placed = self.sdk.submit_order(body).await;
        self.record_mutation();
        let placed = placed?;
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
        // The liveness filter is the load-bearing half (see the doc comment):
        // Alpaca keeps a client_order_id reserved after cancellation, so an
        // unfiltered lookup hands back a DEAD order and the caller records it
        // as the thing protecting a live position.
        Ok(self
            .order_by_client_order_id(client_order_id)
            .await?
            .filter(|o| is_live_order_status(o.status.as_deref()))
            .map(|o| o.id))
    }

    /// The broker's order for one of OUR client order ids, in ANY status, or
    /// `None` if the broker has no order under that key (a 404).
    ///
    /// Resolves an order submission whose outcome is unknown (#78): a
    /// `place_order` error can arrive after Alpaca accepted the order -- a 5xx
    /// on the response, a timeout, or the SDK's same-key retry refused as a
    /// duplicate. Whether an order exists under the key is the only reliable
    /// answer, and unlike [`Self::order_id_by_client_order_id`] a filled or
    /// cancelled order still counts: it was placed.
    pub async fn order_by_client_order_id(
        &self,
        client_order_id: &str,
    ) -> Result<Option<BrokerOrderRef>, VendorError> {
        self.pace().await;
        let found =
            Self::not_found_is_none(self.sdk.get_order_by_client_order_id(client_order_id).await)?;
        Ok(found.map(|o| BrokerOrderRef {
            status: serde_json::to_value(o.status)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string)),
            id: o.id,
        }))
    }

    /// Cancel every open broker order. Not a new-order path — cancellation
    /// carries no risk exposure, so this goes direct to the broker (principle
    /// #2 only governs order *creation*). RateGate-paced like every other call.
    pub async fn cancel_all_orders(&self) -> Result<Vec<CancelOutcome>, VendorError> {
        self.pace().await;
        let results = self.sdk.cancel_all_orders().await;
        self.record_mutation();
        let results = results?;
        Ok(results
            .into_iter()
            .map(|r| cancel_outcome_from(r.id, r.status))
            .collect())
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
    /// The broker's latest touch for this symbol, or `None` when it has no
    /// quote (a 404).
    ///
    /// Returns a typed `Touch` rather than a JSON body: the SDK's REST quote
    /// models carry `Decimal` since 0.3.0, so there is no longer any reason to
    /// hand a string back for the caller to re-parse. The stream models are
    /// still f64 — that is a different path (`feed-handlers`), and it still
    /// parses raw text.
    ///
    /// Equities and crypto use different endpoints and different response
    /// shapes; the SDK's two data clients own that difference, which is what
    /// `quote_url` used to hand-roll.
    pub async fn latest_quote(
        &self,
        alpaca_symbol: &str,
        asset_class: AssetClass,
    ) -> Result<Option<crate::risk::context::Touch>, VendorError> {
        Ok(self
            .latest_quote_detailed(alpaca_symbol, asset_class)
            .await?
            .map(|(touch, _)| touch))
    }

    /// [`Self::latest_quote`], plus the exchanges at the touch. An equity read
    /// asks for [`Self::equity_quote_feed`]'s tape; crypto has no feed to pick.
    ///
    /// If Alpaca refuses the pinned feed itself ([`refuses_feed`]: an
    /// entitlement that lapsed after the deploy-time probe passed), the read is
    /// asked once more with no feed, the account default, which is what it was
    /// before the pin existed. Losing the quote instead would leave the risk
    /// check with none: marketability and freshness pass a missing quote, the
    /// protective sweep places stops unchecked, and the extended-hours close
    /// has no price: an operator's is refused, and a service principal's
    /// becomes a next-open market order. The fallback is never silent: it is
    /// logged, counted (`equity_quote_feed_refused_total`), marked in the
    /// returned [`QuoteMeta`] so the ticket says so, and reported by the
    /// risk-health probe as `quote_feed`. It is marked only when the default
    /// then answers, so a request that fails either way is not blamed on the
    /// feed.
    pub async fn latest_quote_detailed(
        &self,
        alpaca_symbol: &str,
        asset_class: AssetClass,
    ) -> Result<Option<(crate::risk::context::Touch, QuoteMeta)>, VendorError> {
        self.pace().await;
        let mut req = alpaca_rs_client::data::requests::LatestRequest::new([alpaca_symbol]);
        let mut pinned_feed_refused = false;
        let quotes = match asset_class {
            AssetClass::Crypto => {
                Self::not_found_is_none(self.crypto_data.latest_quotes(&req).await)?
            }
            _ => {
                req.feed = self.equity_quote_feed;
                match self.stock_data.latest_quotes(&req).await {
                    Err(alpaca_rs_client::Error::Api {
                        status, message, ..
                    }) if req.feed.is_some() && refuses_feed(status) => {
                        let pinned = self.equity_quote_feed().unwrap_or("?");
                        req.feed = None;
                        self.pace().await;
                        let fallback =
                            Self::not_found_is_none(self.stock_data.latest_quotes(&req).await)?;
                        pinned_feed_refused = true;
                        self.quote_feed_refused_at_ns.store(
                            common::time::now_unix_ns(),
                            std::sync::atomic::Ordering::Relaxed,
                        );
                        metrics::counter!("equity_quote_feed_refused_total", "feed" => pinned)
                            .increment(1);
                        tracing::warn!(
                            feed = pinned,
                            status,
                            error = %message,
                            symbol = alpaca_symbol,
                            "pinned equity quote feed refused; using the account's default feed"
                        );
                        fallback
                    }
                    r => Self::not_found_is_none(r)?,
                }
            }
        };
        Ok(quotes
            .and_then(|r| r.quotes.get(alpaca_symbol).cloned())
            .map(|q| {
                (
                    crate::risk::context::Touch {
                        bid: q.bid_price,
                        ask: q.ask_price,
                        ts_ns: q.timestamp.timestamp_nanos_opt().unwrap_or(0),
                    },
                    QuoteMeta {
                        bid_exchange: q.bid_exchange,
                        ask_exchange: q.ask_exchange,
                        pinned_feed_refused,
                    },
                )
            }))
    }

    /// An equity's split-adjusted daily bars over the last
    /// [`daily_bars_window_days`]`(sessions)` calendar days, oldest first,
    /// for the ticket's suggested bracket levels. Display input only: nothing
    /// on the order path reads it.
    ///
    /// One paced request: no `limit` of ours, so the SDK's page size (10000
    /// bars) holds the whole window (about 1.5 times `sessions` days) and its
    /// page-following never fires an unpaced second call. Asked on [`Self::equity_quote_feed`]'s tape,
    /// with the same refusal fallback as [`Self::latest_quote_detailed`],
    /// counted as `equity_bars_feed_refused_total` (not the quote metric:
    /// the risk-health banner is about quotes); the returned flag says the
    /// pinned feed was refused and these are the account default's bars. A
    /// 404 (no such symbol) is no bars.
    pub async fn daily_bars(
        &self,
        alpaca_symbol: &str,
        sessions: u32,
    ) -> Result<(Vec<DailyBar>, bool), VendorError> {
        use alpaca_rs_client::data::{Adjustment, BarsRequest, Sort, TimeFrame};
        self.pace().await;
        let mut req = BarsRequest::new([alpaca_symbol], TimeFrame::DAY);
        req.start =
            Some(chrono::Utc::now() - chrono::Duration::days(daily_bars_window_days(sessions)));
        // Split-adjusted, like idea-scout's read: a split must not read as a
        // huge true range.
        req.adjustment = Some(Adjustment::Split);
        req.sort = Some(Sort::Asc);
        req.feed = self.equity_quote_feed;
        let mut refused = false;
        let bars = match self.stock_data.bars_for_symbol(alpaca_symbol, &req).await {
            Err(alpaca_rs_client::Error::Api {
                status, message, ..
            }) if req.feed.is_some() && refuses_feed(status) => {
                let pinned = self.equity_quote_feed().unwrap_or("?");
                req.feed = None;
                self.pace().await;
                let fallback = Self::not_found_is_none(
                    self.stock_data.bars_for_symbol(alpaca_symbol, &req).await,
                )?;
                refused = true;
                metrics::counter!("equity_bars_feed_refused_total", "feed" => pinned).increment(1);
                tracing::warn!(
                    feed = pinned,
                    status,
                    error = %message,
                    symbol = alpaca_symbol,
                    "pinned equity feed refused for daily bars; using the account's default feed"
                );
                fallback
            }
            r => Self::not_found_is_none(r)?,
        };
        Ok((
            bars.map(|r| daily_bars_from(&r.bars)).unwrap_or_default(),
            refused,
        ))
    }

    /// Pin the tape equity latest-quote reads ask for. See
    /// [`parse_equity_quote_feed`].
    pub fn with_equity_quote_feed(
        mut self,
        feed: Option<alpaca_rs_client::data::DataFeed>,
    ) -> Self {
        self.equity_quote_feed = feed;
        self
    }

    /// The pinned equity quote tape, as the wire names it, or `None` for the
    /// account's default.
    pub fn equity_quote_feed(&self) -> Option<&'static str> {
        self.equity_quote_feed.map(|f| f.as_str())
    }

    /// Whether the pinned feed was refused (and the account default used) at
    /// or after `since_ns`. Never true while nothing is pinned.
    pub fn quote_feed_refused_since(&self, since_ns: i64) -> bool {
        let at = self
            .quote_feed_refused_at_ns
            .load(std::sync::atomic::Ordering::Relaxed);
        at != 0 && at >= since_ns
    }

    pub async fn clock_open(&self) -> Result<Option<bool>, VendorError> {
        self.pace().await;
        // `Option` because callers must be able to tell "the market is shut"
        // from "we could not find out" — the calendar-aware validators skip
        // freshness and marketability checks on a closed market, and a failed
        // lookup reading as `false` would skip them wrongly.
        Ok(Some(self.sdk.get_clock().await?.is_open))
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
        // The SDK percent-encodes the symbol segment, which crypto needs
        // ("BTC/USD" -> "BTC%2FUSD").
        let pos = Self::not_found_is_none(self.sdk.get_position(alpaca_symbol).await)?;
        Ok(pos.map(|p| position_snapshot_from(p.qty, p.qty_available)))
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
    /// Broker facts for one asset (`GET /v2/assets/{symbol}`): whether an
    /// order may open it, and whether it may be shorted. A 404 is a
    /// definitive "not listed"; any other failure is `None`, which the
    /// opening gate treats as "cannot verify" (fails closed) and the
    /// shortability gate as unknown (the broker's own check is the backstop).
    pub async fn fetch_asset(&self, alpaca_symbol: &str) -> Option<crate::risk::asset::AssetFacts> {
        use crate::risk::asset::{AssetFacts, Listing};
        use alpaca_rs_client::trading::enums::{AssetClass as SdkClass, AssetStatus};
        self.pace().await;
        match self.sdk.get_asset(alpaca_symbol).await {
            Ok(asset) => Some(AssetFacts {
                listing: Listing::from_flags(
                    matches!(asset.status, AssetStatus::Active),
                    asset.tradable,
                    matches!(asset.asset_class, SdkClass::UsEquity),
                ),
                shortable: asset.shortable,
            }),
            Err(alpaca_rs_client::Error::Api { status: 404, .. }) => Some(AssetFacts::NOT_LISTED),
            Err(e) => {
                tracing::warn!(error = %e, symbol = %alpaca_symbol, "fetch_asset failed");
                None
            }
        }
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
        let positions = self.sdk.get_positions().await?;
        Ok(positions.iter().map(broker_position).collect())
    }

    /// [`Self::list_positions`] with the broker's valuation of each position
    /// (gap #25). One paced call, the same one. Only `GET /positions` reads
    /// it; every order-path consumer keeps [`Self::list_positions`].
    pub async fn list_positions_valued(
        &self,
    ) -> Result<Vec<(BrokerPosition, BrokerPositionValuation)>, VendorError> {
        self.pace().await;
        let positions = self.sdk.get_positions().await?;
        Ok(positions
            .iter()
            .map(|p| (broker_position(p), BrokerPositionValuation::from(p)))
            .collect())
    }

    /// Account snapshot (`equity`/`last_equity`). Backs `GET /account/equity`
    /// (bot-runtime's `day_start_equity` baseline + sizing input).
    pub async fn get_account(&self) -> Result<BrokerAccount, VendorError> {
        self.pace().await;
        let a = self.sdk.get_account().await?;
        // Kept as strings on this boundary type: the account-P&L path parses
        // them itself, and re-formatting a Decimal here would put a second
        // representation of money between the broker and the ledger.
        Ok(BrokerAccount {
            equity: a.equity.to_string(),
            last_equity: a.last_equity.to_string(),
        })
    }

    /// The account's spendable and blocked state (`GET /v2/account`), for
    /// `GET /account/summary`. One paced call, the same one `get_account`
    /// makes; the kill-switch path keeps its two-field type untouched.
    pub async fn get_account_summary(&self) -> Result<BrokerAccountSummary, VendorError> {
        self.pace().await;
        Ok(self.sdk.get_account().await?.into())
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
        let resp = self.auth(self.client.delete(&url)).send().await;
        self.record_mutation();
        let resp = resp?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await?;
            return Err(VendorError::Status(status.as_u16(), text));
        }
        Ok(())
    }

    /// One broker order's status by id (`GET /v2/orders/{id}`), or `None` if
    /// the broker does not know the id (404). See [`Self::order_by_id`], which
    /// this wraps.
    pub async fn order_status_by_id(
        &self,
        broker_order_id: &str,
    ) -> Result<Option<OrderStatusRef>, VendorError> {
        Ok(self.order_by_id(broker_order_id).await?.map(|(s, _)| s))
    }

    /// One broker order by id (`GET /v2/orders/{id}`): its status and filled
    /// quantity, plus the whole body verbatim. `None` if the broker does not
    /// know the id (404). Backs the protection sweep's check of a recorded
    /// protective order that has fallen out of the symbol's newest-orders
    /// page: absent from a page is not evidence it is dead. The body is kept
    /// so a stop found live this way can be counted as coverage like a listed
    /// one (`F-20`), with no second call.
    ///
    /// Hand-rolled on `self.client` so the call is bounded by the configured
    /// timeout; one paced call. Only the status and the filled quantity (a
    /// decimal STRING, never parsed through a float) are decoded here.
    pub async fn order_by_id(
        &self,
        broker_order_id: &str,
    ) -> Result<Option<(OrderStatusRef, Box<RawValue>)>, VendorError> {
        self.pace().await;
        let url = format!(
            "{}/v2/orders/{}",
            self.trading_base.trim_end_matches('/'),
            broker_order_id
        );
        let resp = self.auth(self.client.get(&url)).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(VendorError::Status(status.as_u16(), text));
        }
        let parsed: OrderStatusRef =
            serde_json::from_str(&text).map_err(|e| VendorError::Parse(e.to_string()))?;
        let body = RawValue::from_string(text).map_err(|e| VendorError::Parse(e.to_string()))?;
        Ok(Some((parsed, body)))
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
    #[test]
    fn the_quote_feed_is_sip_iex_or_the_account_default() {
        use alpaca_rs_client::data::DataFeed;
        assert_eq!(super::parse_equity_quote_feed(""), Ok(None));
        assert_eq!(super::parse_equity_quote_feed("  "), Ok(None));
        assert_eq!(
            super::parse_equity_quote_feed("sip"),
            Ok(Some(DataFeed::Sip))
        );
        assert_eq!(
            super::parse_equity_quote_feed(" SIP "),
            Ok(Some(DataFeed::Sip))
        );
        assert_eq!(
            super::parse_equity_quote_feed("iex"),
            Ok(Some(DataFeed::Iex))
        );
        // A delayed tape fails every order's freshness gate; a typo must not
        // quietly change the tape. Both fail boot.
        for bad in ["delayed_sip", "sips", "otc", "overnight", "boats", "1"] {
            assert!(super::parse_equity_quote_feed(bad).is_err(), "{bad}");
        }
    }

    /// Captured `GET /v2/assets/{symbol}` shapes, kept verbatim from the
    /// bodies the hand-rolled parser was written against.
    const SHORTABLE_TRUE: &str = r#"{"id":"b0b6dd9d-8b9b-48a9-ba46-b9d54906e415","class":"us_equity","exchange":"NASDAQ","symbol":"AAPL","status":"active","tradable":true,"shortable":true}"#;
    const SHORTABLE_FALSE: &str = r#"{"id":"c1c7ee0e-9c0c-49b0-cb57-c0e65017f526","class":"us_equity","exchange":"NYSE","symbol":"SOXL","status":"active","tradable":true,"shortable":false}"#;
    const SHORTABLE_ABSENT: &str = r#"{"id":"d2d8ff1f-0d1d-40c1-dc68-d1f76128a637","class":"us_equity","exchange":"NASDAQ","symbol":"AAPL","status":"active","tradable":true}"#;

    use super::*;

    /// #93: the broker's phases, as `/v3/clock` returned them for a half day
    /// (2025-11-28 13:30 ET -> `post`) and a holiday (2025-12-25 -> `closed`).
    #[test]
    fn broker_phases_map_onto_the_us_session() {
        use alpaca_rs_client::trading::enums::MarketPhase;
        let parse = |s: &str| serde_json::from_str::<MarketPhase>(&format!("\"{s}\"")).unwrap();
        assert_eq!(
            session_phase_from_broker(&parse("pre")),
            Some(UsSessionPhase::PreMarket)
        );
        assert_eq!(
            session_phase_from_broker(&parse("core")),
            Some(UsSessionPhase::Regular)
        );
        assert_eq!(
            session_phase_from_broker(&parse("post")),
            Some(UsSessionPhase::AfterHours)
        );
        assert_eq!(
            session_phase_from_broker(&parse("closed")),
            Some(UsSessionPhase::Closed)
        );
        assert_eq!(session_phase_from_broker(&parse("lunch")), None);
        assert_eq!(session_phase_from_broker(&parse("auction")), None);
    }

    /// The mapping only: a clock keeps the broker's token beside the US equity
    /// phase, and its times come out as Unix ns whatever offset they carried.
    #[test]
    fn a_broker_clock_maps_with_its_token_and_times() {
        let c: alpaca_rs_client::trading::models::ClockV3 =
            serde_json::from_value(serde_json::json!({
                "market": {"acronym": "NYSE", "name": "New York Stock Exchange",
                           "timezone": "America/New_York", "mic": "XNYS", "bic": null},
                "timestamp": "2025-11-28T13:30:00-05:00", "is_market_day": true,
                "next_market_open": "2025-12-01T09:30:00-05:00",
                "next_market_close": "2025-12-01T16:00:00-05:00",
                "phase": "post", "phase_until": "2025-11-28T17:00:00-05:00"
            }))
            .unwrap();
        let m = session_clock_from_broker(&c).unwrap();
        assert_eq!(m.phase, Some(UsSessionPhase::AfterHours));
        assert_eq!(m.broker_phase, "post");
        assert!(m.is_market_day);
        // 2025-11-28 17:00 EST is 22:00 UTC.
        assert_eq!(m.phase_until_ns, 1_764_367_200_000_000_000);
        assert_eq!(m.broker_ts_ns, 1_764_354_600_000_000_000);
        assert!(m.next_open_ns < m.next_close_ns);

        let mut lunch = c.clone();
        lunch.phase = serde_json::from_str("\"lunch\"").unwrap();
        let m = session_clock_from_broker(&lunch).unwrap();
        assert_eq!((m.phase, m.broker_phase.as_str()), (None, "lunch"));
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

    /// Alpaca answers `DELETE /v2/orders` with a MULTI-STATUS array: the
    /// overall 200 says nothing about whether any individual cancel worked, so
    /// success has to be read per element. The SDK now types the element; this
    /// is the rule applied to it.
    #[test]
    fn cancel_outcome_marks_2xx_as_success_and_others_as_failure() {
        let ok = cancel_outcome_from(Some("o1".into()), Some(200));
        assert!(ok.success);
        assert_eq!(ok.broker_order_id, "o1");

        let bad = cancel_outcome_from(Some("o2".into()), Some(422));
        assert!(!bad.success);
        assert_eq!(bad.http_status, "422");
    }

    /// One unusable element must degrade, not fail the whole cancel report —
    /// otherwise a single odd row hides every successful cancel beside it.
    #[test]
    fn cancel_outcome_degrades_a_missing_id_or_status_rather_than_failing() {
        let degraded = cancel_outcome_from(None, None);
        assert_eq!(degraded.broker_order_id, "unknown");
        assert!(
            !degraded.success,
            "an unknown status must never read as success"
        );
        assert_eq!(degraded.http_status, "null");
    }

    #[test]
    fn broker_position_decodes_minimal_shape_ignoring_extra_fields() {
        let json = r#"{"symbol":"AAPL","qty":"10","avg_entry_price":"150.25","asset_class":"us_equity","side":"long"}"#;
        let pos: BrokerPosition = serde_json::from_str(json).unwrap();
        assert_eq!(pos.symbol, "AAPL");
        assert_eq!(pos.qty, "10");
        assert_eq!(pos.avg_entry_price, "150.25");
        assert_eq!(pos.asset_class.as_deref(), Some("us_equity"));
    }

    #[test]
    fn broker_account_decodes_minimal_shape_ignoring_extra_fields() {
        let json = r#"{"id":"x","equity":"103508.77","last_equity":"100000.00","cash":"5000"}"#;
        let acct: BrokerAccount = serde_json::from_str(json).unwrap();
        assert_eq!(acct.equity, "103508.77");
        assert_eq!(acct.last_equity, "100000.00");
    }

    /// Shortability is PER ASSET (`SOXL` is not shortable, `AAPL` is), and the
    /// flag is read straight off the SDK's `Asset`. Same bodies the hand-rolled
    /// parser was tested against, now asserting the SDK decodes them
    /// identically — so this stays a wire test, not a tautology.
    #[test]
    fn the_sdk_reads_the_shortable_flag_both_ways() {
        let yes: alpaca_rs_client::trading::models::Asset =
            serde_json::from_str(SHORTABLE_TRUE).expect("asset body parses");
        assert_eq!(yes.shortable, Some(true));

        let no: alpaca_rs_client::trading::models::Asset =
            serde_json::from_str(SHORTABLE_FALSE).expect("asset body parses");
        assert_eq!(no.shortable, Some(false));
    }

    /// An absent flag must read as UNKNOWN, not as "not shortable". The risk
    /// gate degrades open on `None` — the broker's own submit-time rejection is
    /// the backstop — so a missing field must never masquerade as a refusal.
    #[test]
    fn an_absent_shortable_flag_is_unknown_not_false() {
        let unknown: alpaca_rs_client::trading::models::Asset =
            serde_json::from_str(SHORTABLE_ABSENT).expect("asset body parses");
        assert_eq!(unknown.shortable, None);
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

    /// A recorded protective order missing from the symbol's newest-orders page
    /// is looked up by id. A 404 is "unknown to the broker" (a value), any other
    /// failure stays an error -- folding them together would let an outage read
    /// as "the stop is dead" and trigger a re-arm.
    #[tokio::test]
    async fn order_status_by_id_reads_the_status_and_maps_404_to_none() {
        use axum::{extract::Path, http::StatusCode, routing::get, Json, Router};

        let app = Router::new().route(
            "/v2/orders/{id}",
            get(|Path(id): Path<String>| async move {
                match id.as_str() {
                    "live" => Ok(Json(
                        serde_json::json!({"id": "live", "status": "held", "filled_qty": "0"}),
                    )),
                    "gone" => Err(StatusCode::NOT_FOUND),
                    _ => Err(StatusCode::INTERNAL_SERVER_ERROR),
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

        assert_eq!(
            client.order_status_by_id("live").await.unwrap(),
            Some(OrderStatusRef {
                status: Some("held".into()),
                filled_qty: Some("0".into())
            })
        );
        assert_eq!(client.order_status_by_id("gone").await.unwrap(), None);
        assert!(
            client.order_status_by_id("broken").await.is_err(),
            "a 500 is not evidence the order is dead"
        );
        // The full read keeps the body verbatim, so the sweep can count a stop
        // found this way as coverage (`F-20`).
        let (found, body) = client.order_by_id("live").await.unwrap().unwrap();
        assert_eq!(found.status.as_deref(), Some("held"));
        let body: serde_json::Value = serde_json::from_str(body.get()).unwrap();
        assert_eq!(body["id"], "live");
        assert!(client.order_by_id("gone").await.unwrap().is_none());
        assert!(client.order_by_id("broken").await.is_err());
    }

    /// #77. The SDK used to build its own `reqwest::Client::new()` -- no
    /// timeout -- so a broker that accepts the connection and never answers
    /// hung `place_order` (and the OMS loop awaiting a protective placement)
    /// forever. The SDK clients now carry the configured timeout
    /// (alpaca-rs-client 0.4.1 `HttpOptions`).
    #[tokio::test]
    async fn sdk_calls_are_bounded_by_the_configured_timeout() {
        use axum::{routing::any, Router};

        let app = Router::new().fallback(any(|| async {
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
            ""
        }));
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
            std::time::Duration::from_millis(300),
            std::time::Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS),
        );
        let body = crate::submit::protect::to_alpaca_body(
            &crate::submit::protect::plan(
                "buy",
                rust_decimal::Decimal::ONE,
                rust_decimal::Decimal::from(100),
                rust_decimal::Decimal::from(50),
            )
            .unwrap(),
            "AAPL",
            "capy-timeout-prot-0",
            contracts::registry::AssetClass::UsEquity,
        );

        // Concurrent, so the test costs one retry budget (3 x 300ms + 1s + 2s),
        // not four. Its own 30s bound turns "never returns" into a failure.
        let (clock, position, account, order) =
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                tokio::join!(
                    client.clock_open(),
                    client.position_snapshot("AAPL"),
                    client.get_account(),
                    client.place_order(&body),
                )
            })
            .await
            .expect("SDK calls hung past 30s: they are not bounded by the configured timeout");
        assert!(clock.is_err(), "clock must fail, not hang");
        assert!(position.is_err(), "position must fail, not hang");
        assert!(account.is_err(), "account must fail, not hang");
        assert!(order.is_err(), "place_order must fail, not hang");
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

    /// #154 second review: every call that can change the open orders -- an
    /// order placement, a single cancel, the account-wide cancel -- bumps the
    /// mutation generation the open-orders cache is keyed on, whatever the
    /// call returns. Reads do not. On the one shared client, so Close, panic
    /// and the protection sweep invalidate exactly as order submission does.
    #[tokio::test]
    async fn every_open_order_mutation_bumps_the_generation_and_reads_do_not() {
        use axum::{
            http::StatusCode,
            routing::{delete, get},
            Json, Router,
        };

        let app = Router::new()
            .route(
                "/v2/orders",
                get(|| async { Json(serde_json::json!([])) })
                    .post(|| async { StatusCode::INTERNAL_SERVER_ERROR })
                    .delete(|| async { Json(serde_json::json!([])) }),
            )
            .route(
                "/v2/orders/{id}",
                delete(|| async { StatusCode::NOT_FOUND }),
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
            std::time::Duration::from_secs(2),
            std::time::Duration::from_secs(2),
        );
        assert_eq!(client.mutation_generation(), 0);

        client.list_open_orders().await.unwrap();
        assert_eq!(client.mutation_generation(), 0, "a read changes nothing");

        // The protection sweep's own order shape: one of the callers this
        // invalidation must cover.
        let body = crate::submit::protect::plan::to_alpaca_body(
            &crate::submit::protect::plan::ProtectiveStop {
                side: "sell".into(),
                qty: rust_decimal::Decimal::new(1, 3),
                stop_price: rust_decimal::Decimal::from(10),
                limit_price: rust_decimal::Decimal::from(9),
            },
            "BTC/USD",
            "capy-generation-test",
            contracts::registry::AssetClass::Crypto,
        );
        assert!(client.place_order(&body).await.is_err());
        assert_eq!(
            client.mutation_generation(),
            1,
            "a failed placement may still have placed"
        );

        assert!(client.cancel_order_by_id("gone").await.is_err());
        assert_eq!(client.mutation_generation(), 2);

        client.cancel_all_orders().await.unwrap();
        assert_eq!(client.mutation_generation(), 3);
    }
}

#[cfg(test)]
mod live_status_tests {
    use super::{is_live_order_status, position_snapshot_from};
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
        let reserved = position_snapshot_from(Decimal::from(9), Some(Decimal::ZERO));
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
        let short = position_snapshot_from(Decimal::from(-9), Some(Decimal::from(-9)));
        assert_eq!(short.qty, Decimal::from(-9));
    }

    /// A body that does not parse yields `None` rather than a zero that would
    /// read as "no position".
    #[test]
    fn an_unparseable_position_body_is_not_a_zero_position() {
        // A missing `qty_available` means nothing is reserved: it falls back
        // to `qty`, never to zero, which would read as "cannot size against
        // this" for a completely free position.
        let unreserved = position_snapshot_from(Decimal::from(9), None);
        assert_eq!(unreserved.qty_available, Decimal::from(9));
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
