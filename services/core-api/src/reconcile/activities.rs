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

use crate::submit::account_costs::{AccountCost, KIND_CRYPTO_CASH_FEE, KIND_EQUITY_REG_FEE};
use crate::submit::account_funding::AccountFunding;
use crate::submit::adjustments::{PositionAdjustment, KIND_CRYPTO_FEE_IN_KIND, KIND_SPLIT};

/// Alpaca's venue key in the instrument registry.
const VENUE: &str = "alpaca";

/// The shape shared by the two UN-attributable fee kinds: a cash amount, prose,
/// and no symbol. Lenient, like every vendor payload here.
#[derive(Debug, Deserialize)]
struct CashFeeRow {
    id: String,
    #[serde(default)]
    net_amount: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    symbol: Option<String>,
    created_at: String,
}

/// A `CFEE` "(USD)" or a `FEE` (`TAF`/`REG`/`CAT`) row -> [`AccountCost`]
/// (B5-BL9a).
///
/// `Ok(None)` means "not an un-attributable cash fee" — either it carries a
/// symbol (so it is the in-kind leg, handled by [`cfee_to_adjustment`]) or it
/// has no amount to record. A zero amount is kept, not skipped: the broker
/// stating a zero fee is information, and dropping it would make "charged
/// nothing" and "never told us" the same.
pub fn activity_to_account_cost(
    raw: &serde_json::value::RawValue,
    activity_type: &str,
) -> Result<Option<AccountCost>, String> {
    let row: CashFeeRow =
        serde_json::from_str(raw.get()).map_err(|e| format!("cash fee parse: {e}"))?;

    // A symbol means it is attributable in kind -- not this table's business.
    if row.symbol.is_some() {
        return Ok(None);
    }
    let Some(amount) = row.net_amount.as_deref() else {
        return Ok(None);
    };
    let net_amount = Decimal::from_str(amount)
        .map_err(|e| format!("cash fee {} amount {amount:?}: {e}", row.id))?;

    let kind = match activity_type {
        "CFEE" => KIND_CRYPTO_CASH_FEE,
        "FEE" => KIND_EQUITY_REG_FEE,
        other => {
            return Err(format!(
                "cash fee {}: unexpected activity type {other:?}",
                row.id
            ))
        }
    };

    let ts_ns = common::time::rfc3339_to_unix_ns(&row.created_at)
        .map_err(|e| format!("cash fee {} created_at {:?}: {e}", row.id, row.created_at))?;

    Ok(Some(AccountCost {
        broker_activity_id: row.id,
        kind,
        net_amount,
        description: row.description.unwrap_or_default(),
        ts_ns,
    }))
}

/// A `JNLC` journal row -> [`AccountFunding`] (`F-14a`).
///
/// `Ok(None)` means the row carries no amount to record. Unlike the fee paths
/// there is no "skip" case here: every `JNLC` with an amount is funding, and a
/// silently dropped deposit would understate lifetime funding and overstate
/// all-time P&L by exactly its size.
///
/// A zero journal is KEPT, for the same reason a zero fee is: the broker
/// stating zero is information, and dropping it would make "moved nothing" and
/// "never told us" the same.
pub fn jnlc_to_funding(
    raw: &serde_json::value::RawValue,
) -> Result<Option<AccountFunding>, String> {
    let row: CashFeeRow =
        serde_json::from_str(raw.get()).map_err(|e| format!("jnlc parse: {e}"))?;

    let Some(amount) = row.net_amount.as_deref() else {
        return Ok(None);
    };
    let net_amount =
        Decimal::from_str(amount).map_err(|e| format!("jnlc {} amount {amount:?}: {e}", row.id))?;

    // `created_at`, not `date`: the vendor sends both and they DISAGREE by a
    // day on this account's only row (date 2026-03-26, created_at
    // 2026-03-27T08:22:43Z). `created_at` is the timestamp every other activity
    // path here parses, so using it keeps one definition of when an activity
    // happened rather than two.
    let ts_ns = common::time::rfc3339_to_unix_ns(&row.created_at)
        .map_err(|e| format!("jnlc {} created_at {:?}: {e}", row.id, row.created_at))?;

    Ok(Some(AccountFunding {
        broker_activity_id: row.id,
        net_amount,
        description: row.description.unwrap_or_default(),
        ts_ns,
    }))
}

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

/// One leg of a `SPLIT` activity (F-43).
#[derive(Debug, Deserialize)]
struct SplitRow {
    id: String,
    #[serde(default)]
    symbol: Option<String>,
    #[serde(default)]
    qty: Option<String>,
    created_at: String,
}

/// One leg of an Alpaca `SPLIT` activity -> [`PositionAdjustment`] (F-43).
///
/// Alpaca records a split as two legs sharing a `group_id`, each with a
/// signed `qty`: `REMOVE` takes the old shares off the position (`-10`) and
/// `ADD` puts the new ones on (`0.166666667` for AMTD's 1:60 on 2026-10-19).
/// Recording both, signed as given, moves our quantity by exactly what the
/// broker's moved, so the ledger follows broker truth with no ratio of ours.
///
/// `Ok(None)` = a leg that moves nothing. `Err` = malformed or unresolvable;
/// the caller counts and logs it.
pub fn split_to_adjustment(
    raw: &serde_json::value::RawValue,
    registry: &Registry,
) -> Result<Option<PositionAdjustment>, String> {
    let row: SplitRow = serde_json::from_str(raw.get()).map_err(|e| format!("split parse: {e}"))?;
    let (Some(symbol), Some(qty_s)) = (row.symbol.as_deref(), row.qty.as_deref()) else {
        return Err(format!("split {}: no symbol or qty", row.id));
    };
    let qty_delta =
        Decimal::from_str(qty_s).map_err(|e| format!("split {} qty {qty_s:?}: {e}", row.id))?;
    if qty_delta.is_zero() {
        return Ok(None);
    }
    // A split row carries no asset class, and only equities split, so it is
    // resolved as one: a registry instrument, or the synthetic `SYM.US` id
    // the rest of the platform uses for that stock (DECISIONS 20).
    let instrument_id = registry
        .resolve_broker(VENUE, symbol, Some("us_equity"))
        .ok_or_else(|| format!("split {}: unresolvable symbol {symbol:?}", row.id))?
        .into_owned();
    // The posting time. AMTD's legs posted at 17:29:45Z on the ex-date, after
    // that morning's fills, so the guard in `net_position` (an adjustment
    // counts only after a fill) admits them.
    let ts_ns = common::time::rfc3339_to_unix_ns(&row.created_at)
        .map_err(|e| format!("split {} created_at {:?}: {e}", row.id, row.created_at))?;
    Ok(Some(PositionAdjustment {
        broker_activity_id: row.id,
        instrument_id,
        qty_delta,
        // A split has no price: the cost of the position is unchanged.
        price: Decimal::ZERO,
        kind: KIND_SPLIT,
        ts_ns,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reg() -> Registry {
        Registry::load_default().expect("registry loads")
    }

    // --- splits (F-43) ---

    /// The split walk's real page from the paper account: AMTD's 1:60.
    const SPLIT_PAGE: &str = include_str!("../../tests/fixtures/alpaca_activities_split_amtd.json");

    fn split_rows() -> Vec<Box<serde_json::value::RawValue>> {
        serde_json::from_str(SPLIT_PAGE).expect("the captured page parses as list_activities does")
    }

    /// Golden (F-43): both legs become adjustments, signed as Alpaca gave
    /// them, on `AMTD.US` (not in the registry, so the synthetic equity id),
    /// at their posting time. Together they move the ledger from 10 to the
    /// broker's 0.166666667.
    #[test]
    fn amtds_split_legs_become_signed_adjustments() {
        let legs: Vec<PositionAdjustment> = split_rows()
            .iter()
            .map(|raw| {
                split_to_adjustment(raw, &reg())
                    .unwrap()
                    .expect("a leg moves shares")
            })
            .collect();
        assert_eq!(legs.len(), 2);
        let ts = common::time::rfc3339_to_unix_ns("2026-10-19T17:29:45.063112Z").unwrap();
        for leg in &legs {
            assert_eq!(leg.instrument_id, "AMTD.US");
            assert_eq!(leg.kind, KIND_SPLIT);
            assert_eq!(leg.price, Decimal::ZERO);
            assert_eq!(leg.ts_ns, ts);
        }
        assert_eq!(
            legs[0].broker_activity_id,
            "20261019000000000::c815d17b-30be-4aff-927a-e6d96d02005d"
        );
        assert_eq!(
            legs[0].qty_delta,
            Decimal::from_str("-10").unwrap(),
            "REMOVE"
        );
        assert_eq!(
            legs[1].qty_delta,
            Decimal::from_str("0.166666667").unwrap(),
            "ADD"
        );
        let ledger: Decimal = Decimal::from(10) + legs.iter().map(|l| l.qty_delta).sum::<Decimal>();
        assert_eq!(
            ledger,
            Decimal::from_str("0.166666667").unwrap(),
            "the broker's quantity"
        );
    }

    /// The real REMOVE leg, with one field changed.
    fn remove_leg_with(from: &str, to: &str) -> Box<serde_json::value::RawValue> {
        let first = split_rows().remove(0).get().to_string();
        assert!(first.contains(from), "{from} not in {first}");
        serde_json::value::RawValue::from_string(first.replacen(from, to, 1)).unwrap()
    }

    #[test]
    fn a_split_leg_that_moves_nothing_is_skipped() {
        let raw = remove_leg_with("\"qty\":\"-10\"", "\"qty\":\"0\"");
        assert_eq!(split_to_adjustment(&raw, &reg()), Ok(None));
    }

    /// A leg without its quantity cannot be applied, and guessing would put
    /// the ledger somewhere the broker is not: it is an error, counted and
    /// logged by the walk.
    #[test]
    fn a_split_leg_without_a_quantity_is_an_error() {
        let raw = remove_leg_with("\"qty\":\"-10\",", "");
        assert!(split_to_adjustment(&raw, &reg()).is_err());
    }

    #[test]
    fn a_split_leg_on_an_unresolvable_symbol_is_an_error() {
        let raw = remove_leg_with("\"symbol\":\"AMTD\"", "\"symbol\":\"AM TD\"");
        assert!(split_to_adjustment(&raw, &reg()).is_err());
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

    /// The cash leg of a crypto fee: no symbol, a `net_amount`, and therefore
    /// un-attributable (B5-BL9a). Real payload, 2026-08-06.
    #[test]
    fn the_crypto_cash_leg_becomes_an_account_cost() {
        let j = r#"{"id":"cfee-usd-1","activity_type":"CFEE","net_amount":"-0.04",
            "description":"Coin Pair Transaction Fee (USD)",
            "created_at":"2026-08-05T04:21:40.195119Z"}"#;
        let c = activity_to_account_cost(&raw(j), "CFEE")
            .unwrap()
            .expect("kept");
        assert_eq!(c.kind, KIND_CRYPTO_CASH_FEE);
        assert_eq!(c.net_amount, Decimal::from_str("-0.04").unwrap());
        assert!(c.description.contains("(USD)"));
    }

    /// Equity regulatory pass-throughs. The prose is retained because it is the
    /// ONLY link back to what caused the charge.
    #[test]
    fn an_equity_regulatory_fee_becomes_an_account_cost_keeping_its_description() {
        let j = r#"{"id":"fee-taf-1","activity_type":"FEE","activity_sub_type":"TAF",
            "net_amount":"-0.01",
            "description":"TAF fee for proceed of 4 shares (4 trades) on 2026-08-05",
            "created_at":"2026-08-06T00:15:52.430684Z"}"#;
        let c = activity_to_account_cost(&raw(j), "FEE")
            .unwrap()
            .expect("kept");
        assert_eq!(c.kind, KIND_EQUITY_REG_FEE);
        assert!(
            c.description.contains("4 shares"),
            "the vendor prose is the only link back to the cause: {}",
            c.description
        );
    }

    /// A row WITH a symbol is the in-kind leg and belongs to
    /// `position_adjustments`, not here. Recording it in both would
    /// double-count the same fee.
    #[test]
    fn a_row_with_a_symbol_is_not_an_account_cost() {
        let j = r#"{"id":"x","activity_type":"CFEE","symbol":"BTCUSD","qty":"-0.0000005",
            "net_amount":"0","created_at":"2026-08-05T04:21:30.064828Z"}"#;
        assert!(activity_to_account_cost(&raw(j), "CFEE").unwrap().is_none());
    }

    /// The sign is preserved, never abs()'d — a rebate must not be recordable
    /// as a charge.
    #[test]
    fn a_positive_amount_stays_positive() {
        let j = r#"{"id":"rebate","activity_type":"FEE","net_amount":"0.25",
            "created_at":"2026-08-06T00:15:52.430684Z"}"#;
        let c = activity_to_account_cost(&raw(j), "FEE")
            .unwrap()
            .expect("kept");
        assert!(c.net_amount > Decimal::ZERO, "{}", c.net_amount);
    }

    /// A zero fee is RECORDED, not skipped. The broker saying "zero" is
    /// information; dropping it would make "charged nothing" and "never told
    /// us" indistinguishable.
    #[test]
    fn a_zero_amount_is_recorded_rather_than_skipped() {
        let j = r#"{"id":"zero","activity_type":"FEE","net_amount":"0",
            "created_at":"2026-08-06T00:15:52.430684Z"}"#;
        let c = activity_to_account_cost(&raw(j), "FEE")
            .unwrap()
            .expect("kept");
        assert_eq!(c.net_amount, Decimal::ZERO);
    }

    /// Pagination must advance across rows that are correctly SKIPPED.
    #[test]
    fn activity_id_reads_the_id_of_a_skipped_row() {
        let j = r#"{"id":"x1","activity_type":"CFEE","net_amount":"-0.04"}"#;
        assert_eq!(activity_id(j).as_deref(), Some("x1"));
    }

    /// THE REAL PAYLOAD from the paper account, captured 2026-09-08 with curl
    /// against `/v2/account/activities?activity_types=JNLC`. Hand-written
    /// fixtures are banned here for cause (CLAUDE.md legacy lessons): the old
    /// system's fabricated ones stayed green while real frames failed.
    ///
    /// This single row is the account's ENTIRE funding history.
    #[test]
    fn the_real_funding_row_becomes_thirty_thousand_dollars() {
        let j = r#"{"id":"20260326000000000::a6b6982f-4abf-4db4-b754-2514b3b46ca7",
            "activity_type":"JNLC","date":"2026-03-26",
            "created_at":"2026-03-27T08:22:43.388507Z","net_amount":"30000",
            "description":"","status":"executed","currency":"USD"}"#;
        let f = jnlc_to_funding(&raw(j)).unwrap().expect("kept");
        assert_eq!(
            f.broker_activity_id,
            "20260326000000000::a6b6982f-4abf-4db4-b754-2514b3b46ca7"
        );
        assert_eq!(f.net_amount, Decimal::from_str("30000").unwrap());
        // created_at (the 27th), NOT date (the 26th) -- they disagree, and one
        // definition of "when" is the point.
        assert_eq!(f.ts_ns, 1_774_599_763_388_507_000);
    }

    /// A withdrawal must stay negative. Recording one as funding ADDED would
    /// overstate lifetime funding and understate all-time P&L by twice its size.
    #[test]
    fn a_withdrawal_stays_negative() {
        let j = r#"{"id":"jnlc-out","activity_type":"JNLC","net_amount":"-500",
            "created_at":"2026-04-01T08:22:43.388507Z"}"#;
        let f = jnlc_to_funding(&raw(j)).unwrap().expect("kept");
        assert!(f.net_amount < Decimal::ZERO, "{}", f.net_amount);
    }

    #[test]
    fn a_journal_with_no_amount_is_skipped() {
        let j = r#"{"id":"jnlc-empty","activity_type":"JNLC",
            "created_at":"2026-04-01T08:22:43.388507Z"}"#;
        assert!(jnlc_to_funding(&raw(j)).unwrap().is_none());
    }

    /// Same rule as the fee paths: an unparseable vendor timestamp is an error,
    /// never an epoch-0 row.
    #[test]
    fn an_unparseable_journal_timestamp_is_an_error() {
        let j = r#"{"id":"jnlc-bad","activity_type":"JNLC","net_amount":"1",
            "created_at":"march"}"#;
        assert!(jnlc_to_funding(&raw(j)).is_err());
    }
}
