//! Build the risk engine's `MarketContext` from Alpaca REST responses. Pure
//! parsing (no I/O — the caller fetches the bytes). Crypto is always open;
//! equities follow the clock and fail closed (treated as closed) when the clock
//! is unavailable, so a missing clock never lets a freshness/marketability check
//! run against a stale quote.

use contracts::registry::AssetClass;
use rust_decimal::Decimal;

use crate::risk::context::{MarketContext, RiskLimits, Touch};

/// Assemble the `MarketContext`. Crypto ⇒ always open. Equity ⇒ the clock's
/// `is_open`, defaulting to CLOSED when the clock is unknown.
pub fn build_context(
    quote: Option<Touch>,
    asset_class: AssetClass,
    clock_open: Option<bool>,
    now_ns: i64,
    limits: RiskLimits,
    max_quote_age_ns: i64,
) -> MarketContext {
    let market_open = match asset_class {
        AssetClass::Crypto => true,
        _ => clock_open.unwrap_or(false),
    };
    MarketContext {
        quote,
        market_open,
        now_ns,
        limits,
        max_quote_age_ns,
        // Shortability + net position are threaded in by the caller
        // (`http::build_market_context`) after this base is built; the pure
        // parser has no access to the broker asset flag or the OMS ledger.
        shortable: None,
        net_position: Decimal::ZERO,
        listing: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::registry::AssetClass;
    use rust_decimal::Decimal;

    fn limits() -> crate::risk::context::RiskLimits {
        crate::risk::context::RiskLimits {
            max_notional: Decimal::from(1_000_000),
            max_qty: None,
        }
    }

    #[test]
    fn crypto_is_always_open_ignoring_clock() {
        let ctx = build_context(None, AssetClass::Crypto, Some(false), 10, limits(), 1_000);
        assert!(ctx.market_open);
    }

    #[test]
    fn equity_uses_clock_and_defaults_closed_when_unknown() {
        let open = build_context(None, AssetClass::UsEquity, Some(true), 10, limits(), 1_000);
        assert!(open.market_open);
        let unknown = build_context(None, AssetClass::UsEquity, None, 10, limits(), 1_000);
        assert!(
            !unknown.market_open,
            "unknown clock must fail closed to closed-market"
        );
    }
}
