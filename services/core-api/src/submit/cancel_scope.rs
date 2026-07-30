//! Symbol-scoped (per-instrument) order cancellation — the ONE implementation,
//! shared by `POST /positions/{instrument_id}/cancel-orders`
//! (`submit::http::cancel_orders_for_instrument`) and the admin panic sweep
//! (`admin::panic`).
//!
//! Cancellation is not on the order path: a cancel creates no order, so
//! CLAUDE.md principle #2 does not apply and these calls go direct to the
//! broker. They are still `RateGate`-paced like every other broker call, via
//! the one shared `TradingClient`.
//!
//! # The symbol trap
//!
//! **A cancel is issued against the SLASHED, submission-time venue symbol**
//! (`Venue::symbol`, e.g. `BTC/USD`) — the same string
//! `submit::order::build_alpaca_order` submits with. It is **not** the
//! slashless `order_stream_symbol` (`BTCUSD`) that
//! `submit::http::position_lookup_symbol` returns for position lookups. The two
//! differ for every crypto instrument (the LESSONS crypto slashless-symbol
//! rule), and they coincide for equities, which is why only a crypto test
//! catches a mix-up.
//!
//! Getting this wrong fails **silently and dangerously**: Alpaca returns an
//! empty open-orders list for the wrong symbol, this module cancels nothing,
//! reports success, and the caller proceeds believing the instrument's
//! protective bracket legs are gone when they are still resting. In the panic
//! sweep that means a market close racing a live stop — both can fill, and the
//! position ends up short. [`cancel_scope_symbol`] exists so the choice is a
//! named, tested decision rather than a field access.
//!
//! # Never account-wide
//!
//! `TradingClient::cancel_all_orders` (`DELETE /v2/orders`) cancels **every**
//! open order in the account, including the broker-held bracket/OCO legs that
//! are the only protection every bot position has (CLAUDE.md principle #6). It
//! has exactly one legitimate caller — `admin::cancel`, the explicit
//! `/admin/orders/cancel-all` button. Nothing that intends to touch one
//! instrument may use it.

use contracts::registry::Venue;
use serde::{Deserialize, Serialize};

use super::alpaca::{TradingClient, VendorError};

/// The venue symbol a CANCEL must be issued against: the **slashed**,
/// submission-time symbol. See this module's doc for why this is a named
/// function and not `venue.symbol.clone()` at each call site.
pub fn cancel_scope_symbol(venue: &Venue) -> String {
    venue.symbol.clone()
}

/// Per-instrument cancel counts. `failed` is non-zero when the broker refused
/// one or more individual cancels; the sweep continues regardless, because a
/// single un-cancellable order must not stop the other cancels from happening.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct CancelTally {
    pub canceled: usize,
    pub failed: usize,
}

/// Minimal shape of a raw `GET /v2/orders` element: just enough to re-check
/// the symbol and read the id. Vendor JSON is untrusted intermediate data.
#[derive(Deserialize)]
struct OpenOrderRef {
    #[serde(default)]
    id: String,
    #[serde(default)]
    symbol: String,
}

/// Filter raw `GET /v2/orders` objects to just the ids belonging to
/// `target_symbol` — re-validates the vendor's own query-level symbol filter
/// rather than trusting it alone. A malformed element is skipped, never fails
/// the batch. An empty `id` is dropped: `DELETE /v2/orders/` with an empty id
/// is the account-wide endpoint, which is the exact blast radius this module
/// exists to avoid.
pub(crate) fn ids_to_cancel_for_symbol(
    raw_orders: &[Box<serde_json::value::RawValue>],
    target_symbol: &str,
) -> Vec<String> {
    raw_orders
        .iter()
        .filter_map(|raw| serde_json::from_str::<OpenOrderRef>(raw.get()).ok())
        .filter(|o| o.symbol == target_symbol && !o.id.is_empty())
        .map(|o| o.id)
        .collect()
}

/// Cancel every open broker order on ONE venue symbol.
///
/// `symbol` must come from [`cancel_scope_symbol`]. `instrument_id` is for
/// logging only — it never reaches the broker.
///
/// Returns the tally **and the broker order ids that were actually cancelled**,
/// so a caller building an audit summary reports only real cancellations. The
/// `Err` arm is reserved for a failure of the open-orders *listing*: if the
/// caller cannot even learn what is resting, it must not assume the instrument
/// is now unencumbered. Individual cancel failures are counted in
/// `tally.failed`, not propagated — one stuck order must not prevent the rest
/// from being cancelled.
pub async fn cancel_open_orders_for_symbol(
    client: &TradingClient,
    symbol: &str,
    instrument_id: &str,
) -> Result<(CancelTally, Vec<String>), VendorError> {
    let raw_orders = client.list_open_orders_for_symbol(symbol).await?;
    let ids = ids_to_cancel_for_symbol(&raw_orders, symbol);
    let mut tally = CancelTally::default();
    let mut canceled_ids = Vec::with_capacity(ids.len());
    for id in ids {
        match client.cancel_order_by_id(&id).await {
            Ok(()) => {
                tally.canceled += 1;
                canceled_ids.push(id);
            }
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    broker_order_id = %id,
                    instrument_id,
                    symbol,
                    "cancel_order_by_id failed"
                );
                tally.failed += 1;
            }
        }
    }
    Ok((tally, canceled_ids))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::submit::http::position_lookup_symbol;
    use contracts::registry::Registry;

    #[test]
    fn a_cancel_uses_the_slashed_submission_symbol_not_the_position_symbol() {
        // THE SYMBOL TRAP. A cancel issued against the SLASHLESS symbol
        // (BTCUSD) matches no open orders at Alpaca, cancels nothing, and
        // reports success -- leaving the bracket legs live while the flatten
        // sells into them. The two strings must stay distinguishable, and this
        // module must always pick the slashed one.
        let reg = Registry::load_default().unwrap();
        let v = reg.get("BTC-USD.X").unwrap().venues.get("alpaca").unwrap();
        assert_eq!(cancel_scope_symbol(v), "BTC/USD");
        assert_eq!(position_lookup_symbol(v), "BTCUSD");
        assert_ne!(
            cancel_scope_symbol(v),
            position_lookup_symbol(v),
            "crypto cancel and position symbols must differ -- if they ever \
             converge, re-read this module's doc before deleting this test"
        );
    }

    #[test]
    fn an_equity_cancel_symbol_is_the_plain_symbol() {
        let reg = Registry::load_default().unwrap();
        let v = reg.get("AAPL.US").unwrap().venues.get("alpaca").unwrap();
        assert_eq!(cancel_scope_symbol(v), "AAPL");
        // For equities the two happen to coincide; that coincidence is exactly
        // why the crypto case above is the one that catches the bug.
        assert_eq!(position_lookup_symbol(v), "AAPL");
    }

    #[test]
    fn ids_to_cancel_for_symbol_returns_only_the_target_symbols_order_ids() {
        let raw: Vec<Box<serde_json::value::RawValue>> = vec![
            serde_json::value::RawValue::from_string(
                r#"{"id":"order-aapl-1","symbol":"AAPL","status":"new"}"#.to_string(),
            )
            .unwrap(),
            serde_json::value::RawValue::from_string(
                r#"{"id":"order-msft-1","symbol":"MSFT","status":"new"}"#.to_string(),
            )
            .unwrap(),
        ];
        let ids = ids_to_cancel_for_symbol(&raw, "AAPL");
        assert_eq!(ids, vec!["order-aapl-1".to_string()]);
    }

    #[test]
    fn ids_to_cancel_for_symbol_skips_a_malformed_element_not_the_batch() {
        // Valid JSON (a bare string), but not an order object -- RawValue::from_string
        // requires syntactically valid JSON, so the malformed fixture must be
        // semantically wrong (not deserializable into OpenOrderRef) rather than
        // syntactically invalid JSON.
        let raw: Vec<Box<serde_json::value::RawValue>> = vec![
            serde_json::value::RawValue::from_string("\"not an object\"".to_string()).unwrap(),
            serde_json::value::RawValue::from_string(
                r#"{"id":"order-aapl-1","symbol":"AAPL","status":"new"}"#.to_string(),
            )
            .unwrap(),
        ];
        let ids = ids_to_cancel_for_symbol(&raw, "AAPL");
        assert_eq!(ids, vec!["order-aapl-1".to_string()]);
    }

    #[test]
    fn ids_to_cancel_for_symbol_ignores_an_element_with_an_empty_id() {
        // A cancel keyed on "" would hit DELETE /v2/orders/ -- the account-wide
        // endpoint -- which is the exact blast radius this module exists to
        // avoid. The filter must drop it.
        let raw: Vec<Box<serde_json::value::RawValue>> =
            vec![serde_json::value::RawValue::from_string(
                r#"{"id":"","symbol":"AAPL","status":"new"}"#.to_string(),
            )
            .unwrap()];
        assert!(ids_to_cancel_for_symbol(&raw, "AAPL").is_empty());
    }

    #[test]
    fn an_empty_tally_is_the_default() {
        assert_eq!(
            CancelTally::default(),
            CancelTally {
                canceled: 0,
                failed: 0
            }
        );
    }
}
