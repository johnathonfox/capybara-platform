//! Build the risk engine's `MarketContext` from Alpaca REST responses. Pure
//! parsing (no I/O — the caller fetches the bytes). Crypto is always open;
//! equities follow the clock and fail closed (treated as closed) when the clock
//! is unavailable, so a missing clock never lets a freshness/marketability check
//! run against a stale quote.

use contracts::registry::AssetClass;
use rust_decimal::Decimal;
use serde::Deserialize;
use std::str::FromStr;

use crate::risk::context::{MarketContext, RiskLimits, Touch};

#[derive(Deserialize)]
struct QuoteEnvelope {
    quote: Option<QuoteBody>,
}
#[derive(Deserialize)]
struct QuoteBody {
    bp: Option<Box<serde_json::value::RawValue>>,
    ap: Option<Box<serde_json::value::RawValue>>,
    t: Option<String>,
}
#[derive(Deserialize)]
struct Clock {
    is_open: Option<bool>,
}

/// Parse Alpaca's latest-quote body into a `Touch`. Prices arrive as JSON
/// numbers; we parse the raw wire text straight into `Decimal`, never routing
/// through `f64`. Any missing field ⇒ `None` (quote-dependent checks then skip).
pub fn parse_latest_quote(body: &str) -> Option<Touch> {
    let env: QuoteEnvelope = serde_json::from_str(body).ok()?;
    let q = env.quote?;
    let bid = Decimal::from_str(q.bp?.get().trim()).ok()?;
    let ask = Decimal::from_str(q.ap?.get().trim()).ok()?;
    let ts_ns = q.t.and_then(|s| rfc3339_to_ns(&s)).unwrap_or(0);
    Some(Touch { bid, ask, ts_ns })
}

pub fn parse_clock_open(body: &str) -> Option<bool> {
    serde_json::from_str::<Clock>(body)
        .ok()
        .and_then(|c| c.is_open)
}

fn rfc3339_to_ns(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|dt| dt.timestamp_nanos_opt().unwrap_or(0))
}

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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::registry::AssetClass;
    use rust_decimal::Decimal;
    use std::str::FromStr;

    fn limits() -> crate::risk::context::RiskLimits {
        crate::risk::context::RiskLimits {
            max_notional: Decimal::from(1_000_000),
            max_qty: None,
        }
    }

    #[test]
    fn parses_alpaca_latest_quote() {
        let body =
            r#"{"symbol":"AAPL","quote":{"bp":190.10,"ap":190.20,"t":"2026-07-14T13:30:00Z"}}"#;
        let t = parse_latest_quote(body).unwrap();
        assert_eq!(t.bid, Decimal::from_str("190.10").unwrap());
        assert_eq!(t.ask, Decimal::from_str("190.20").unwrap());
        assert!(t.ts_ns > 0);
    }

    #[test]
    fn missing_quote_is_none() {
        assert!(parse_latest_quote(r#"{"symbol":"AAPL"}"#).is_none());
        assert!(parse_latest_quote("not json").is_none());
    }

    #[test]
    fn parses_clock_open() {
        assert_eq!(parse_clock_open(r#"{"is_open":true}"#), Some(true));
        assert_eq!(parse_clock_open(r#"{"is_open":false}"#), Some(false));
        assert_eq!(parse_clock_open("nope"), None);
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
