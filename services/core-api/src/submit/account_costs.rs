//! Broker fees that cannot be attributed to an instrument, recorded at the
//! ACCOUNT level (B5-BL9a).
//!
//! B5-BL9 corrected the in-kind crypto fee because Alpaca *names* it — a `CFEE`
//! row with a `symbol` and a signed `qty`. Two other real costs carry no symbol
//! at all:
//!
//! - `CFEE` "Coin Pair Transaction Fee (USD)" — the cash fee on a crypto sell.
//! - `FEE` (`TAF`/`REG`/`CAT`) — equity regulatory pass-throughs, routinely
//!   batched across several trades.
//!
//! # Not allocating them is the design, not a shortcut
//!
//! Nothing here splits a cost across strategies, and nothing should. Matching by
//! nearest timestamp is guessing; pro-rating by volume assumes a fee/volume
//! relationship the batching makes false. The repo's standing rule when an
//! instrument cannot be resolved is to skip rather than guess
//! (`reconcile::activities`), and a strategy is no different.
//!
//! **The consequence, stated rather than hidden:** per-strategy realized P&L
//! stays slightly optimistic, by whatever share of these costs that strategy
//! caused. Recording them account-wide makes the SIZE of that optimism visible
//! instead of unknown — which is the honest improvement available without
//! inventing an allocation.

use rust_decimal::Decimal;
use sqlx::{PgPool, Row};

/// The cash leg of a crypto fee (`CFEE`, "(USD)").
pub const KIND_CRYPTO_CASH_FEE: i16 = 1;
/// An equity regulatory pass-through (`FEE`: `TAF`, `REG`, `CAT`).
pub const KIND_EQUITY_REG_FEE: i16 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountCost {
    pub broker_activity_id: String,
    pub kind: i16,
    /// Signed USD. Negative is a cost — the sign is preserved rather than
    /// `abs()`'d so a rebate can never be recorded as a charge.
    pub net_amount: Decimal,
    pub description: String,
    pub ts_ns: i64,
}

/// Insert one cost. `Ok(false)` means it was already recorded — the expected
/// outcome of a re-read, not an error.
pub async fn insert_cost(pool: &PgPool, c: &AccountCost) -> Result<bool, sqlx::Error> {
    let res = sqlx::query(
        "INSERT INTO account_costs
             (broker_activity_id, kind, net_amount, description, ts_ns)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (broker_activity_id) DO NOTHING",
    )
    .bind(&c.broker_activity_id)
    .bind(c.kind)
    .bind(c.net_amount)
    .bind(&c.description)
    .bind(c.ts_ns)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}

/// Total un-attributable cost over all time, signed (negative == cost).
///
/// Deliberately a single account-wide number. Anything finer would imply an
/// attribution this data cannot support.
pub async fn total(pool: &PgPool) -> Result<Decimal, sqlx::Error> {
    let row = sqlx::query("SELECT COALESCE(SUM(net_amount), 0) AS total FROM account_costs")
        .fetch_one(pool)
        .await?;
    Ok(row.get::<Decimal, _>("total"))
}

/// Totals split by kind, for a breakdown that stays account-level.
pub async fn totals_by_kind(pool: &PgPool) -> Result<Vec<(i16, Decimal)>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT kind, COALESCE(SUM(net_amount), 0) AS total
         FROM account_costs GROUP BY kind ORDER BY kind",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| (r.get::<i16, _>("kind"), r.get::<Decimal, _>("total")))
        .collect())
}
