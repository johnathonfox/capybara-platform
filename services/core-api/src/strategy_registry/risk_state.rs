//! The kill switch's durable state: peak equity and the halt latch (#86).
//!
//! bot-runtime evaluates `max_drawdown_kill_pct` against the highest equity it
//! has seen and latches a halt when a kill switch fires. Both lived in process
//! memory, so any restart -- a deploy, a reschedule, the active-version watcher
//! -- forgot them. This stores them per `(strategy_id, version)` so a restart of
//! the same version resumes where it was, while a new version starts fresh the
//! way its backtest did.
//!
//! The bot reports; it never reads a decision back. Both writes are monotonic
//! (the peak only rises, a halt is set once), so a retried or out-of-order
//! report cannot lower the peak or clear a halt.

use rust_decimal::Decimal;
use sqlx::{PgPool, Row};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RiskState {
    pub peak_equity: Option<Decimal>,
    pub halted_at_ns: Option<i64>,
    pub halt_reason: Option<String>,
}

pub async fn get(
    pool: &PgPool,
    strategy_id: &str,
    version: i32,
) -> Result<Option<RiskState>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT peak_equity, halted_at_ns, halt_reason FROM strategy_risk_state
          WHERE strategy_id = $1 AND version = $2",
    )
    .bind(strategy_id)
    .bind(version)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|r| RiskState {
        peak_equity: r.get("peak_equity"),
        halted_at_ns: r.get("halted_at_ns"),
        halt_reason: r.get("halt_reason"),
    }))
}

/// Raise the stored peak to `peak_equity` if it is higher. Never lowers it.
pub async fn record_peak(
    pool: &PgPool,
    strategy_id: &str,
    version: i32,
    peak_equity: Decimal,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO strategy_risk_state (strategy_id, version, peak_equity)
         VALUES ($1, $2, $3)
         ON CONFLICT (strategy_id, version) DO UPDATE
           SET peak_equity = GREATEST(COALESCE(strategy_risk_state.peak_equity, EXCLUDED.peak_equity),
                                      EXCLUDED.peak_equity),
               updated_at  = now()",
    )
    .bind(strategy_id)
    .bind(version)
    .bind(peak_equity)
    .execute(pool)
    .await?;
    Ok(())
}

/// Latch a halt. The FIRST halt's time and reason are kept.
pub async fn record_halt(
    pool: &PgPool,
    strategy_id: &str,
    version: i32,
    halted_at_ns: i64,
    reason: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO strategy_risk_state (strategy_id, version, halted_at_ns, halt_reason)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (strategy_id, version) DO UPDATE
           SET halted_at_ns = COALESCE(strategy_risk_state.halted_at_ns, EXCLUDED.halted_at_ns),
               halt_reason  = COALESCE(strategy_risk_state.halt_reason, EXCLUDED.halt_reason),
               updated_at   = now()",
    )
    .bind(strategy_id)
    .bind(version)
    .bind(halted_at_ns)
    .bind(reason)
    .execute(pool)
    .await?;
    Ok(())
}
