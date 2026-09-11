//! Cash into and out of the account (`JNLC`), so lifetime funding is knowable
//! (`F-14a`).
//!
//! # Why this is not just another `account_costs` kind
//!
//! A fee reduces equity and is a COST. A journal moves cash across the account
//! boundary and is not a gain or a loss at all. Folding the two into one table
//! would make `costs_total` mean two different things, and any all-time P&L
//! built on it would be wrong by the size of the deposit — on this account, by
//! $30,000 against a balance of roughly that.
//!
//! # All-time P&L is computed by the caller, not here
//!
//! `equity - net_funding` needs equity, which is a broker call. `account_pnl`
//! deliberately makes none, so this module reports funding and the account
//! panel — which already holds equity from `GET /account/equity` — does the
//! subtraction. That keeps the ledger read broker-free and puts the arithmetic
//! where both numbers already are.

use rust_decimal::Decimal;
use sqlx::{PgPool, Row};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountFunding {
    /// Alpaca's activity id; the primary key, so a re-walk is idempotent.
    pub broker_activity_id: String,
    /// Signed USD. Positive is cash in, negative is cash out.
    pub net_amount: Decimal,
    pub description: String,
    pub ts_ns: i64,
}

/// Insert one funding row. `Ok(false)` means it was already recorded — the
/// expected outcome of the re-walk, not an error.
pub async fn insert_funding(pool: &PgPool, f: &AccountFunding) -> Result<bool, sqlx::Error> {
    let res = sqlx::query(
        "INSERT INTO account_funding
             (broker_activity_id, net_amount, description, ts_ns)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (broker_activity_id) DO NOTHING",
    )
    .bind(&f.broker_activity_id)
    .bind(f.net_amount)
    .bind(&f.description)
    .bind(f.ts_ns)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}

/// How many journals are recorded. The funding walk compares this against how
/// many it just read from the broker (see `reconcile::sweep::funding_shortfall`).
pub async fn recorded_count(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM account_funding")
        .fetch_one(pool)
        .await?;
    Ok(n.unsigned_abs())
}

/// Net lifetime funding: deposits minus withdrawals, signed.
///
/// Returns `Ok(None)` when the table is EMPTY, which is a different fact from
/// `Ok(Some(0))`. Empty means "we have never ingested a journal" — the sweep
/// may be disarmed, or it may not have run yet — and an all-time P&L computed
/// against an assumed zero would report the entire account balance as profit.
/// Zero means the broker really has moved no net cash. The caller must be able
/// to tell those apart, so this refuses to collapse them.
pub async fn net_total(pool: &PgPool) -> Result<Option<Decimal>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT COUNT(*) AS n, COALESCE(SUM(net_amount), 0) AS total FROM account_funding",
    )
    .fetch_one(pool)
    .await?;
    if row.get::<i64, _>("n") == 0 {
        return Ok(None);
    }
    Ok(Some(row.get::<Decimal, _>("total")))
}
