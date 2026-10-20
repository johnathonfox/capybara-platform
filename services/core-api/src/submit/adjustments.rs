//! Position adjustments: signed quantity corrections that reconcile our ledger
//! to broker truth.
//!
//! `net_position` is derived from `oms_orders`' broker-reported `filled_qty`.
//! Alpaca shaves its crypto taker fee IN KIND on the buy, so the reported fill
//! is larger than what becomes available and the difference accrues forever.
//! Alpaca also reports that shave explicitly, as a `CFEE` activity — so this
//! table records a correction the broker NAMED, never one we inferred from a
//! magnitude threshold. That distinction is the point: a threshold is somewhere
//! for a real divergence to hide, and B5-BL9 exists because one did.
//!
//! Kept out of `oms_orders` deliberately: that table is the record of what the
//! broker said filled, and an adjustment is visibly not an order.
//!
//! A stock split is the other correction the broker names (F-43): its `SPLIT`
//! activity removes the old shares and adds the new ones as two signed legs,
//! so applying both makes the quantity the broker's exactly. It changes the
//! share count, not what the shares cost: FIFO rescales the open lots rather
//! than selling them (`leaderboard::fifo`, `FillSource::Split`).

use rust_decimal::Decimal;
use sqlx::{PgPool, Row};

/// Alpaca's in-kind crypto transaction fee (`CFEE`, "Coin Pair Transaction Fee
/// (Non USD)"). Discriminator values are persisted — never renumber one.
pub const KIND_CRYPTO_FEE_IN_KIND: i16 = 1;
/// One leg of a stock split (`SPLIT`, F-43): the broker's old shares removed
/// (negative) or its new shares added (positive).
pub const KIND_SPLIT: i16 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionAdjustment {
    /// Alpaca's activity id. The primary key: stable across pagination and
    /// re-reads, which is what makes re-ingestion idempotent by construction
    /// rather than by remembering to check.
    pub broker_activity_id: String,
    pub instrument_id: String,
    /// Signed, in the instrument's own units. Negative reduces the position.
    pub qty_delta: Decimal,
    /// The fill price the fee was assessed against. Recorded for the audit
    /// trail; FIFO deliberately does NOT price the correction at this value
    /// (see `leaderboard::fetch_fills` — pricing it here would close the lot at
    /// breakeven and make the cost vanish).
    pub price: Decimal,
    pub kind: i16,
    /// The fee's POSTING time, not the time of the fill it references. Alpaca
    /// posts a CFEE hours after its fill (measured 2026-08-06: fill 01:05:53Z,
    /// fee 04:21:30Z), and ordering the correction after the opening buy is
    /// what guarantees FIFO has a lot to consume rather than opening a phantom
    /// short at price zero.
    pub ts_ns: i64,
}

/// Insert one adjustment. `Ok(false)` means this activity id was already
/// recorded — the normal, expected outcome of a re-read, not an error.
pub async fn insert_adjustment(pool: &PgPool, a: &PositionAdjustment) -> Result<bool, sqlx::Error> {
    let res = sqlx::query(
        "INSERT INTO position_adjustments
             (broker_activity_id, instrument_id, qty_delta, price, kind, ts_ns)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (broker_activity_id) DO NOTHING",
    )
    .bind(&a.broker_activity_id)
    .bind(&a.instrument_id)
    .bind(a.qty_delta)
    .bind(a.price)
    .bind(a.kind)
    .bind(a.ts_ns)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}

/// Every adjustment for one instrument, oldest first.
pub async fn adjustments_for(
    pool: &PgPool,
    instrument_id: &str,
) -> Result<Vec<PositionAdjustment>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT broker_activity_id, instrument_id, qty_delta, price, kind, ts_ns
         FROM position_adjustments
         WHERE instrument_id = $1
         ORDER BY ts_ns, broker_activity_id",
    )
    .bind(instrument_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| PositionAdjustment {
            broker_activity_id: r.get("broker_activity_id"),
            instrument_id: r.get("instrument_id"),
            qty_delta: r.get("qty_delta"),
            price: r.get("price"),
            kind: r.get("kind"),
            ts_ns: r.get("ts_ns"),
        })
        .collect())
}
