//! Where the account's P&L came from (`F-14`).
//!
//! The account panel answers "how much" — equity, and the change over a period.
//! It could not answer "from what". This module assembles the provenance:
//! realized P&L per instrument, and the broker costs that are already being
//! recorded but have never been read by anything.
//!
//! # It derives; it does not ingest
//!
//! The obvious design — and the one the backlog entry proposed — is to page
//! Alpaca's `FILL` activities and FIFO them. That would be a SECOND source of
//! truth for facts this platform already holds. `oms_orders` carries every fill
//! that moved this account, orders the platform never placed included: migration
//! `0015` reclassifies those as `origin = 3` and deliberately KEEPS them,
//! because "it is broker truth: it moved the account". `leaderboard::fetch_fills`
//! already reads that stream, plus handovers, plus the in-kind fee corrections
//! from `position_adjustments`.
//!
//! So the fills come from there, and the only thing added here is a different
//! FOLD of the same lot walk — `fifo::realized_pnl_by_instrument`.
//!
//! # Account-wide, per CLAUDE.md principle #9
//!
//! Every figure is an account-level broker fact. Nothing here is partitioned per
//! user, and the view labels itself so a caller cannot render it as one
//! operator's slice of a shared account.
//!
//! # What is deliberately NOT here
//!
//! No allocation of account-level costs to an instrument or a strategy. Those
//! fees carry no symbol and are routinely batched across trades; matching by
//! nearest timestamp is guessing and pro-rating by volume assumes a
//! relationship the batching makes false. `submit::account_costs` states that
//! refusal at length and it is unchanged here — the costs are reported beside
//! the per-instrument rows, never inside them.

use std::collections::BTreeMap;

use rust_decimal::Decimal;
use serde::Serialize;
use sqlx::PgPool;

use crate::leaderboard;
use crate::leaderboard::fifo;
use crate::submit::account_costs::{KIND_CRYPTO_CASH_FEE, KIND_EQUITY_REG_FEE};

/// Operator-facing name for a persisted `account_costs.kind` discriminator.
///
/// An unknown kind is rendered rather than dropped: the discriminators are
/// persisted values, so a row written by a newer build must still show its
/// money here instead of vanishing from a total the operator is reconciling.
pub fn cost_label(kind: i16) -> String {
    match kind {
        KIND_CRYPTO_CASH_FEE => "Crypto fee (cash leg)".to_string(),
        KIND_EQUITY_REG_FEE => "Equity regulatory fee".to_string(),
        other => format!("Unrecognised cost kind {other}"),
    }
}

/// One instrument's realized P&L. Money is a decimal STRING on the wire
/// (CLAUDE.md principle #4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstrumentPnlView {
    pub instrument_id: String,
    pub realized_pnl: String,
}

/// One account-level cost bucket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CostView {
    pub kind: i16,
    pub label: String,
    pub net_amount: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AccountPnlView {
    /// Realized P&L per instrument, descending by magnitude of contribution so
    /// the operator reads the movers first, then by id for determinism.
    pub by_instrument: Vec<InstrumentPnlView>,
    /// The sum of `by_instrument`. Sent rather than left to the caller so every
    /// consumer agrees on the rounding of the total.
    pub realized_pnl_total: String,
    /// Un-attributable broker costs, split by kind. NOT subtracted from
    /// `realized_pnl_total`: they are a different fact, and folding them in
    /// would imply an allocation this data cannot support.
    pub costs: Vec<CostView>,
    pub costs_total: String,
    /// Net lifetime funding (deposits minus withdrawals), or `None` when no
    /// journal has ever been ingested (`F-14a`).
    ///
    /// `None` and `Some("0")` are DIFFERENT and must stay so. `None` means we
    /// have never read a journal — the reconcile sweep may be disarmed, or may
    /// not have run — and an all-time P&L computed against an assumed zero
    /// would report the entire account balance as profit. `Some("0")` means the
    /// broker really has moved no net cash.
    pub funding_total: Option<String>,
    /// Always true. Present so a UI cannot render these as one user's figures
    /// without ignoring an explicit field (principle #9).
    pub account_wide: bool,
}

/// Assemble the view from the ledger.
///
/// Errors are returned rather than swallowed: an empty breakdown and a failed
/// read must never look the same to the panel, which is the SP3 B5 shape.
pub async fn fetch(pool: &PgPool) -> Result<AccountPnlView, sqlx::Error> {
    let fills = leaderboard::fetch_fills(pool).await?;
    let by_instrument = fifo::realized_pnl_by_instrument(&fills);
    let costs = crate::submit::account_costs::totals_by_kind(pool).await?;
    let funding = crate::submit::account_funding::net_total(pool).await?;
    Ok(build(by_instrument, costs, funding))
}

/// The pure half, so ordering and totalling are testable without a database.
pub fn build(
    by_instrument: BTreeMap<String, Decimal>,
    costs: Vec<(i16, Decimal)>,
    funding: Option<Decimal>,
) -> AccountPnlView {
    let realized_pnl_total: Decimal = by_instrument.values().copied().sum();

    // Biggest absolute contribution first; ties broken by id so the order is
    // deterministic rather than dependent on map iteration.
    let mut rows: Vec<(String, Decimal)> = by_instrument.into_iter().collect();
    rows.sort_by(|a, b| b.1.abs().cmp(&a.1.abs()).then_with(|| a.0.cmp(&b.0)));

    let costs_total: Decimal = costs.iter().map(|(_, v)| *v).sum();

    AccountPnlView {
        by_instrument: rows
            .into_iter()
            .map(|(instrument_id, pnl)| InstrumentPnlView {
                instrument_id,
                realized_pnl: pnl.to_string(),
            })
            .collect(),
        realized_pnl_total: realized_pnl_total.to_string(),
        costs: costs
            .into_iter()
            .map(|(kind, net_amount)| CostView {
                kind,
                label: cost_label(kind),
                net_amount: net_amount.to_string(),
            })
            .collect(),
        costs_total: costs_total.to_string(),
        funding_total: funding.map(|f| f.to_string()),
        account_wide: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dec(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn inst(pairs: &[(&str, &str)]) -> BTreeMap<String, Decimal> {
        pairs.iter().map(|(k, v)| (k.to_string(), dec(v))).collect()
    }

    #[test]
    fn rows_are_ordered_by_absolute_contribution() {
        // A large LOSS must outrank a small gain: the operator is reading for
        // what moved the account, and a signed sort would bury it last.
        let v = build(
            inst(&[("AAPL.US", "5"), ("BTC-USD.X", "-90"), ("SPY.US", "20")]),
            vec![],
            None,
        );
        let ids: Vec<&str> = v
            .by_instrument
            .iter()
            .map(|r| r.instrument_id.as_str())
            .collect();
        assert_eq!(ids, ["BTC-USD.X", "SPY.US", "AAPL.US"]);
    }

    #[test]
    fn equal_magnitudes_break_ties_by_id_so_the_order_is_deterministic() {
        let v = build(inst(&[("ZZZ.US", "10"), ("AAA.US", "-10")]), vec![], None);
        let ids: Vec<&str> = v
            .by_instrument
            .iter()
            .map(|r| r.instrument_id.as_str())
            .collect();
        assert_eq!(ids, ["AAA.US", "ZZZ.US"]);
    }

    #[test]
    fn the_total_is_the_signed_sum_not_the_sum_of_magnitudes() {
        let v = build(inst(&[("A", "100"), ("B", "-40")]), vec![], None);
        assert_eq!(v.realized_pnl_total, "60");
    }

    /// Costs are reported BESIDE the realized total, never folded into it.
    /// Subtracting them would imply the per-instrument rows carry their share,
    /// which is exactly the allocation `account_costs` refuses to invent.
    #[test]
    fn costs_are_not_subtracted_from_realized_pnl() {
        let v = build(
            inst(&[("A", "100")]),
            vec![
                (KIND_CRYPTO_CASH_FEE, dec("-0.04")),
                (KIND_EQUITY_REG_FEE, dec("-0.01")),
            ],
            None,
        );
        assert_eq!(v.realized_pnl_total, "100");
        assert_eq!(v.costs_total, "-0.05");
    }

    #[test]
    fn cost_kinds_are_labelled_and_signs_are_preserved() {
        let v = build(
            BTreeMap::new(),
            vec![(KIND_EQUITY_REG_FEE, dec("0.25"))],
            None,
        );
        assert_eq!(v.costs[0].label, "Equity regulatory fee");
        assert_eq!(v.costs[0].net_amount, "0.25", "a rebate stays positive");
    }

    /// A discriminator this build does not know must still carry its money.
    /// Dropping it would silently shrink a total the operator is reconciling
    /// against the broker.
    #[test]
    fn an_unknown_cost_kind_is_rendered_rather_than_dropped() {
        let v = build(BTreeMap::new(), vec![(99, dec("-1.50"))], None);
        assert_eq!(v.costs.len(), 1);
        assert!(v.costs[0].label.contains("99"), "{}", v.costs[0].label);
        assert_eq!(v.costs_total, "-1.50");
    }

    /// An empty account is a legitimate answer and must serialise as empty
    /// lists with zero totals -- never be confused with a failed read, which is
    /// an Err from `fetch` and a different thing entirely.
    #[test]
    fn an_empty_ledger_totals_zero_rather_than_erroring() {
        let v = build(BTreeMap::new(), vec![], None);
        assert!(v.by_instrument.is_empty());
        assert_eq!(v.realized_pnl_total, "0");
        assert_eq!(v.costs_total, "0");
        assert!(v.account_wide);
    }

    /// `None` and `Some(0)` are different facts and the view must keep them so.
    /// Collapsing them would let an all-time P&L be computed against an assumed
    /// zero, reporting the whole account balance as profit.
    #[test]
    fn never_ingested_funding_is_none_not_zero() {
        assert_eq!(build(BTreeMap::new(), vec![], None).funding_total, None);
        assert_eq!(
            build(BTreeMap::new(), vec![], Some(Decimal::ZERO)).funding_total,
            Some("0".to_string())
        );
    }

    #[test]
    fn funding_is_carried_verbatim_and_signed() {
        let v = build(BTreeMap::new(), vec![], Some(dec("30000")));
        assert_eq!(v.funding_total, Some("30000".to_string()));
        let out = build(BTreeMap::new(), vec![], Some(dec("-500")));
        assert_eq!(out.funding_total, Some("-500".to_string()));
    }

    /// Funding is cash across the account boundary, not a gain. It must never
    /// touch the realized total -- on this account that would be a $30,000
    /// error against a balance of roughly that.
    #[test]
    fn funding_does_not_move_realized_pnl() {
        let v = build(inst(&[("A", "12")]), vec![], Some(dec("30000")));
        assert_eq!(v.realized_pnl_total, "12");
    }
}
