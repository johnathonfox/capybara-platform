//! Strategy-version handovers (R-BL5 decision 3).
//!
//! `bot-runtime` reports "I am now running version N, and here is what I hold
//! at this bar's close"; THIS module decides whether that is a handover.
//!
//! The comparison is server-side, inside a transaction, on purpose. It is the
//! single most likely way this feature becomes wrong in production, and it is
//! silent when it happens — so it has exactly one implementation, and a retry
//! of the same report is a no-op rather than a second re-basing.

use rust_decimal::Decimal;
use sqlx::PgPool;

/// One position at the handover mark. `qty` is SIGNED: positive long, negative
/// short.
#[derive(Debug, Clone, PartialEq)]
pub struct MarkedPosition {
    pub instrument_id: String,
    pub qty: Decimal,
    pub mark_px: Decimal,
}

/// Whether a boot at `booted` hands over from `prior`.
///
/// Pure and separately tested — see the test named for the trap. `None` (no
/// previous process ever reported) is NOT a handover: there is no old version
/// to transfer from, and inventing one would attribute a position to a version
/// that never ran.
pub fn handover_needed(prior: Option<i32>, booted: i32) -> bool {
    matches!(prior, Some(p) if p != booted)
}

/// Record that `id` is now running `booted`, emitting one handover row per
/// non-zero position IF AND ONLY IF the previous process booted a different
/// version. Returns how many handover rows were written.
///
/// Idempotent by construction: a second call with the same `booted` finds the
/// running version already equal to it and writes nothing. That matters because
/// the reporter retries on failure — a duplicate report is harmless, while a
/// dropped one silently loses a handover.
pub async fn record_running_version(
    pool: &PgPool,
    id: &str,
    booted: i32,
    ts_ns: i64,
    marks: &[MarkedPosition],
) -> Result<usize, sqlx::Error> {
    let mut tx = pool.begin().await?;
    // Same per-id advisory lock as the rest of this subdomain: two processes
    // for one strategy (a rolling restart's overlap) must not both read the old
    // running version and both emit a handover.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(id)
        .execute(&mut *tx)
        .await?;

    let prior: Option<i32> =
        sqlx::query_scalar("SELECT version FROM strategy_running_versions WHERE id = $1")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;

    let mut written = 0usize;
    if handover_needed(prior, booted) {
        // A flat strategy hands over nothing: there is no position to re-base,
        // so a zero-qty row would be a transfer of nothing that still had to be
        // replayed forever.
        for m in marks.iter().filter(|m| !m.qty.is_zero()) {
            sqlx::query(
                "INSERT INTO strategy_handovers
                   (instrument_id, from_id, from_version, to_id, to_version, qty, mark_px, ts_ns)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
            )
            .bind(&m.instrument_id)
            .bind(id)
            .bind(prior)
            .bind(id)
            .bind(booted)
            .bind(m.qty)
            .bind(m.mark_px)
            .bind(ts_ns)
            .execute(&mut *tx)
            .await?;
            written += 1;
        }
    }

    sqlx::query(
        "INSERT INTO strategy_running_versions (id, version) VALUES ($1,$2)
         ON CONFLICT (id) DO UPDATE SET version = EXCLUDED.version, observed_at = now()",
    )
    .bind(id)
    .bind(booted)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// THE trap, named for it.
    ///
    /// A restart at the SAME version emits nothing. Pod evictions, crashes and
    /// ordinary deploys all restart the process; if this returned true for
    /// them, every one would re-base the position and inflate the old version's
    /// attributed P&L without bound — and nothing about the resulting number
    /// would look wrong, which is what makes it dangerous rather than merely
    /// incorrect.
    #[test]
    fn a_restart_at_the_same_version_is_not_a_handover() {
        assert!(
            !handover_needed(Some(3), 3),
            "a plain restart must emit no handover"
        );
        assert!(
            handover_needed(Some(2), 3),
            "the version actually changed: this is the handover"
        );
        assert!(
            !handover_needed(None, 3),
            "the first ever boot has no old version to hand over FROM"
        );
    }
}
