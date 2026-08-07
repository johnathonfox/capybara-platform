//! Alpaca `CFEE` activity -> [`PositionAdjustment`]. Pure: no I/O, no clock,
//! no database.
//!
//! Split from the sweep because this is where the decisions live — which leg to
//! keep, how the slashless symbol resolves, what the sign means — and those are
//! exactly the decisions an integration test can pass straight over.
//!
//! Alpaca emits TWO `CFEE` rows for a crypto round trip, and only one of them
//! is a position correction:
//!
//! - `"Coin Pair Transaction Fee (Non USD)"` — carries `symbol` and a signed
//!   `qty`. This is the in-kind shave on the BUY: the fee is taken in the coin,
//!   so we received less than `filled_qty` says. **This is the correction.**
//! - `"Coin Pair Transaction Fee (USD)"` — carries `net_amount` and **no
//!   symbol**. The cash fee on the SELL. A real cost, but not attributable to an
//!   instrument (let alone a strategy) from the activity alone, so it is skipped
//!   here and tracked as its own backlog entry rather than guessed at.

use rust_decimal::Decimal;
use serde::Deserialize;
use std::str::FromStr;

use contracts::registry::Registry;

use crate::submit::adjustments::{PositionAdjustment, KIND_CRYPTO_FEE_IN_KIND};

/// Alpaca's venue key in the instrument registry.
const VENUE: &str = "alpaca";

/// Lenient by design: vendor JSON is untrusted intermediate data, not our
/// strict strategy spec, so unknown fields are ignored rather than rejected.
#[derive(Debug, Deserialize)]
struct CfeeRow {
    id: String,
    #[serde(default)]
    symbol: Option<String>,
    #[serde(default)]
    qty: Option<String>,
    #[serde(default)]
    price: Option<String>,
    created_at: String,
}

/// The raw `id` of an activity row, for pagination.
///
/// Deliberately separate from [`cfee_to_adjustment`]: pagination must advance
/// across rows that are correctly SKIPPED, or a page consisting entirely of
/// cash-leg rows wedges the walk on the same page forever.
pub fn activity_id(raw: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct IdOnly {
        id: String,
    }
    serde_json::from_str::<IdOnly>(raw).ok().map(|r| r.id)
}

/// `Ok(None)` = correctly skipped (cash leg, or a zero shave).
/// `Err` = malformed or unresolvable; the caller counts and logs it rather than
/// dropping it silently.
pub fn cfee_to_adjustment(
    raw: &serde_json::value::RawValue,
    registry: &Registry,
) -> Result<Option<PositionAdjustment>, String> {
    let row: CfeeRow = serde_json::from_str(raw.get()).map_err(|e| format!("cfee parse: {e}"))?;

    let (Some(symbol), Some(qty_s)) = (row.symbol.as_deref(), row.qty.as_deref()) else {
        return Ok(None); // the cash leg
    };

    let qty_delta =
        Decimal::from_str(qty_s).map_err(|e| format!("cfee {} qty {qty_s:?}: {e}", row.id))?;
    if qty_delta.is_zero() {
        return Ok(None);
    }

    // Slashless (`BTCUSD`) -- the order-stream form. The registry resolves both
    // it and the slashed data form (`BTC/USD`) to one canonical id. Never do
    // string surgery here: a wrong instrument_id would silently corrupt a
    // DIFFERENT instrument's position, which is far worse than skipping.
    let instrument_id = registry
        .resolve(VENUE, symbol)
        .ok_or_else(|| format!("cfee {}: unresolvable symbol {symbol:?}", row.id))?
        .to_string();

    let price = Decimal::from_str(row.price.as_deref().unwrap_or("0"))
        .map_err(|e| format!("cfee {} price: {e}", row.id))?;

    // The fee's POSTING time, not the time of the fill it references. Alpaca
    // posts a CFEE hours after its fill (measured 2026-08-06: fill 01:05:53Z,
    // fee 04:21:30Z), and that ordering is load bearing -- it guarantees the
    // opening buy is already a lot by the time FIFO consumes this, so the
    // correction can never open a phantom short at price zero.
    let ts_ns = common::time::rfc3339_to_unix_ns(&row.created_at)
        .map_err(|e| format!("cfee {} created_at {:?}: {e}", row.id, row.created_at))?;

    Ok(Some(PositionAdjustment {
        broker_activity_id: row.id,
        instrument_id,
        qty_delta,
        price,
        kind: KIND_CRYPTO_FEE_IN_KIND,
        ts_ns,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reg() -> Registry {
        Registry::load_default().expect("registry loads")
    }

    fn raw(s: &str) -> Box<serde_json::value::RawValue> {
        serde_json::value::RawValue::from_string(s.to_string()).unwrap()
    }

    /// The in-kind leg: this is the whole point. Note the SLASHLESS symbol.
    /// Payload copied from a real paper-account activity, 2026-08-06.
    #[test]
    fn in_kind_leg_becomes_a_negative_adjustment_with_the_canonical_id() {
        let j = r#"{"id":"20260805000000000::d317e6f6","activity_type":"CFEE",
            "description":"Coin Pair Transaction Fee (Non USD)","symbol":"BTCUSD",
            "qty":"-0.0000005","price":"63994.48","net_amount":"0",
            "created_at":"2026-08-05T04:21:30.064828Z"}"#;
        let a = cfee_to_adjustment(&raw(j), &reg()).unwrap().expect("kept");
        assert_eq!(a.broker_activity_id, "20260805000000000::d317e6f6");
        assert_eq!(
            a.instrument_id, "BTC-USD.X",
            "slashless must resolve via the registry"
        );
        assert_eq!(a.qty_delta, Decimal::from_str("-0.0000005").unwrap());
        assert_eq!(a.price, Decimal::from_str("63994.48").unwrap());
        assert_eq!(a.kind, KIND_CRYPTO_FEE_IN_KIND);
        assert_eq!(a.ts_ns, 1_785_903_690_064_828_000);
    }

    /// The cash leg carries no symbol and is NOT a position correction.
    #[test]
    fn cash_leg_is_skipped() {
        let j = r#"{"id":"x1","activity_type":"CFEE","net_amount":"-0.04",
            "description":"Coin Pair Transaction Fee (USD)",
            "created_at":"2026-08-05T04:21:40.195119Z"}"#;
        assert!(cfee_to_adjustment(&raw(j), &reg()).unwrap().is_none());
    }

    #[test]
    fn zero_qty_is_skipped() {
        let j = r#"{"id":"x2","activity_type":"CFEE","symbol":"BTCUSD","qty":"0",
            "price":"1","created_at":"2026-08-05T04:21:40.195119Z"}"#;
        assert!(cfee_to_adjustment(&raw(j), &reg()).unwrap().is_none());
    }

    /// Never guess an instrument. Skipping loses one correction; guessing
    /// corrupts a different instrument's position.
    #[test]
    fn unresolvable_symbol_is_an_error_not_a_guess() {
        let j = r#"{"id":"x3","activity_type":"CFEE","symbol":"DOGEUSD",
            "qty":"-0.1","price":"1","created_at":"2026-08-05T04:21:40.195119Z"}"#;
        let err = cfee_to_adjustment(&raw(j), &reg()).unwrap_err();
        assert!(
            err.contains("DOGEUSD"),
            "the error must name the symbol: {err}"
        );
    }

    #[test]
    fn a_positive_qty_is_carried_through_signed() {
        let j = r#"{"id":"x4","activity_type":"CFEE","symbol":"BTCUSD",
            "qty":"0.0000005","price":"63994.48",
            "created_at":"2026-08-05T04:21:30.064828Z"}"#;
        let a = cfee_to_adjustment(&raw(j), &reg()).unwrap().expect("kept");
        assert!(
            a.qty_delta > Decimal::ZERO,
            "sign must be preserved, not abs()'d"
        );
    }

    /// An unparseable vendor timestamp must be an error, never an epoch-0 row
    /// that would sort before every fill and change how FIFO matches it.
    #[test]
    fn an_unparseable_created_at_is_an_error() {
        let j = r#"{"id":"x5","activity_type":"CFEE","symbol":"BTCUSD",
            "qty":"-0.1","price":"1","created_at":"yesterday"}"#;
        assert!(cfee_to_adjustment(&raw(j), &reg()).is_err());
    }

    /// Pagination must advance across rows that are correctly SKIPPED.
    #[test]
    fn activity_id_reads_the_id_of_a_skipped_row() {
        let j = r#"{"id":"x1","activity_type":"CFEE","net_amount":"-0.04"}"#;
        assert_eq!(activity_id(j).as_deref(), Some("x1"));
    }
}
