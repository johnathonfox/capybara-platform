//! The risk engine's verdict. `Reject` carries **all** violations (not
//! fail-fast) so the UI can surface everything wrong with an order at once. This
//! is the reject contract the submission arm's DLQ (slice D) will record.

/// A stable machine code for a rejection reason — downstream (DLQ, UI, metrics)
/// keys on this, not the free-text message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ViolationCode {
    Malformed,
    UnknownInstrument,
    BadSize,
    MissingPrice,
    Marketable,
    StaleQuote,
    ExceedsNotional,
    ExceedsQty,
    /// A sized order whose size could not be verified against any cap (no
    /// reference price to estimate notional, and no qty cap configured). The
    /// money gate fails closed rather than pass an order it can't bound.
    UnpricedSize,
    BadBracketLeg,
    /// A `sell` that would open or increase a SHORT position (net would go
    /// below zero) on an asset the broker marks non-shortable. Pre-trade gate
    /// on Alpaca's per-asset `shortable` flag (short-trading-design.md).
    NotShortable,
    /// `extended_hours` was requested on an order the broker will not accept
    /// in that session: not a `limit`, a `time_in_force` outside {day, gtc},
    /// or a crypto instrument, which has no session to extend.
    ExtendedHoursUnsupported,
    /// An order that would OPEN or add to a position in an equity the broker
    /// or the platform will not allow opening (DECISIONS 20). Until the A3
    /// asset gate lands, every unregistered `SYM.US` open is refused this way;
    /// closes, flatten and panic never see it.
    NotTradable,
    /// An opening- or closing-auction order (`time_in_force` `opg`/`cls`)
    /// the broker will not take: not a whole-share `market`/`limit` order on
    /// an equity with no order class, or submitted inside the window Alpaca
    /// rejects (opg 09:28-19:00 ET, cls 15:50-19:00 ET on a weekday).
    AuctionUnsupported,
    /// An advanced order class (`bracket`, `oto`, `oco`, `otoco`) on an order
    /// that is not a whole number of shares: a fractional `qty` or any
    /// `notional`. Alpaca takes advanced classes on whole-share orders only
    /// (measured, docs/verification/2026-08-04-r-bl8-bot-emitted-order.md);
    /// without this the refusal came back as a 502 "nothing placed" (F-18).
    FractionalOrderClass,
    /// An advanced order class on a crypto instrument. Alpaca refuses every
    /// advanced class on crypto, whatever the size (bot-runtime spec_boot.rs
    /// records the measured refusal); a crypto position's only broker-held
    /// stop is the post-fill `protective_stop_px` on a buy (F-18).
    CryptoOrderClass,
}

/// One reason an order was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    pub code: ViolationCode,
    pub message: String,
}

/// The verdict: accepted, or rejected with the full set of violations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Accept,
    Reject(Vec<Violation>),
}

impl Decision {
    pub fn is_accept(&self) -> bool {
        matches!(self, Decision::Accept)
    }

    /// The violation codes, in order (empty when accepted). Handy for tests and
    /// for downstream keying.
    pub fn codes(&self) -> Vec<ViolationCode> {
        match self {
            Decision::Accept => Vec::new(),
            Decision::Reject(violations) => violations.iter().map(|v| v.code).collect(),
        }
    }
}
