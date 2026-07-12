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
    BadBracketLeg,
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
