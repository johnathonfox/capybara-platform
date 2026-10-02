//! The market facts the validators need, injected by the caller (D/gateway
//! sources these from the Redis last-value cache and the market calendar). The
//! engine stays pure: it reads this snapshot, never fetches anything.

use rust_decimal::Decimal;

/// Top-of-book at validation time.
#[derive(Debug, Clone)]
pub struct Touch {
    pub bid: Decimal,
    pub ask: Decimal,
    pub ts_ns: i64,
}

/// Operator risk caps applied to every order.
#[derive(Debug, Clone)]
pub struct RiskLimits {
    pub max_notional: Decimal,
    pub max_qty: Option<Decimal>,
}

/// Everything the validators read about the market at decision time.
#[derive(Debug, Clone)]
pub struct MarketContext {
    /// Latest top-of-book, if any. Absent ⇒ quote-dependent checks skip.
    pub quote: Option<Touch>,
    /// Whether the market is open. `false` = full closure → skip freshness and
    /// marketability (the last quote is an intentionally-stale prior close;
    /// rejecting on it would block all pre-open queuing — LESSONS §2).
    pub market_open: bool,
    /// Our clock now, for the freshness check.
    pub now_ns: i64,
    pub limits: RiskLimits,
    /// A quote older than this (during RTH) is stale.
    pub max_quote_age_ns: i64,
    /// The broker's per-asset shortability flag. `Some(false)` gates a
    /// short-opening `sell`; `Some(true)` allows it; `None` = unknown/not
    /// checked (degrade gracefully — the broker still rejects a non-shortable
    /// short at submit, so we never hard-block on a missing flag).
    pub shortable: Option<bool>,
    /// Signed net filled position for this instrument (Σ buys − Σ sells). A
    /// `sell` that drives `net_position − order_qty` below zero opens/increases
    /// a short and is gated by `shortable`.
    pub net_position: Decimal,
    /// The broker's listing for an equity outside `instruments.yaml`, read
    /// only when such an order would open (PLAN A3). `None` = not looked up,
    /// or the lookup failed: the opening gate fails closed on it.
    pub listing: Option<crate::risk::asset::Listing>,
}
