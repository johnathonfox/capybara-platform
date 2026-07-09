//! Shared parse error for crypto venue quote parsers (coinbase/kraken/binance).
//! One error type so callers (feed-handlers) handle all three venues
//! uniformly; each venue module still owns its own frame shape and field
//! mapping.

use thiserror::Error;

use crate::decimal::MoneyError;
use crate::time::TimeError;

/// A venue quote frame was structurally invalid, or a structurally valid
/// field could not be normalized. `Ok(None)` (not this error) covers the
/// "not a quote" case — unknown symbol or a non-ticker/control message.
#[derive(Debug, Error)]
pub enum QuoteParseError {
    #[error("malformed frame: {0}")]
    Malformed(#[from] serde_json::Error),
    #[error(transparent)]
    Money(#[from] MoneyError),
    #[error(transparent)]
    Time(#[from] TimeError),
}
