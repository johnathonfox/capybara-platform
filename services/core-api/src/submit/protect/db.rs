//! The durable side of the protective stop: which filled entries still want
//! one, and recording the broker order that finally provides it.
//!
//! `order_submissions` holds the *intent* (`protective_stop_px`, written at
//! submit time) and the *fact* (`protective_order_id`, written here once the
//! order rests at the broker). Keeping them as two columns is what makes
//! "wanted but not placed" a queryable state rather than something only a
//! running process knows — which is the whole reason principle #6 forbids an
//! in-memory stop.

use rust_decimal::Decimal;

use crate::submit::db::ProtectionShape;
use sqlx::{PgPool, Row};

/// Max rows one sweep will attempt. Each row costs at least one paced broker
/// call, so an unbounded set — exactly what a persistently failing placement
/// would build up — could tie the sweep up indefinitely and starve the
/// reconcile work sharing its interval. Hitting this is logged, never silent.
pub const SWEEP_LIMIT: i64 = 100;

/// An entry that asked for a protective stop, has none recorded, and has a row
/// in the OMS projection saying how it actually filled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    pub client_order_id: String,
    pub instrument_id: String,
    /// `order_submissions.side` code (1 = buy, 2 = sell) — the side that OPENED
    /// the position. The protective order takes the opposite side; see
    /// [`super::plan::plan`].
    pub side: i16,
    pub stop_px: Decimal,
    /// The entry's OMS lifecycle status. Only a terminal one is protected
    /// ([`super::plan::should_protect`]).
    pub status: i32,
    pub filled_qty: Decimal,
    /// Which protective-order key this row is on. Bumped every time a
    /// protective order is cancelled, because Alpaca will not let the previous
    /// key be reused. See [`super::plan::protective_client_order_id`].
    pub attempt: i32,
    /// Who holds this position's protection. The fill trigger places only for
    /// [`ProtectionShape::PostFill`]; an `Attached` bracket is already guarding
    /// the position at fill time and a second stop would double it. The SWEEP
    /// treats both alike, because by then the question is what the broker
    /// actually holds.
    pub shape: ProtectionShape,
}

/// The join both lookups share. An INNER join on `oms_orders`: an entry with no
/// projection row yet cannot have filled, so there is nothing to protect and
/// nothing to report — the sweep picks it up once the projection catches up.
const SELECT: &str = "
    SELECT s.client_order_id, s.instrument_id, s.side, s.protective_stop_px,
           s.protective_attempt, s.protection_shape, o.status, o.filled_qty
      FROM order_submissions s
      JOIN oms_orders o ON o.order_id = s.client_order_id
     WHERE s.protective_stop_px IS NOT NULL
       AND s.protective_order_id IS NULL
       AND s.protection_retired_at IS NULL";

fn to_wanted(r: &sqlx::postgres::PgRow) -> Wanted {
    Wanted {
        client_order_id: r.get("client_order_id"),
        instrument_id: r.get("instrument_id"),
        side: r.get("side"),
        stop_px: r.get("protective_stop_px"),
        status: r.get::<i16, _>("status") as i32,
        filled_qty: r.get("filled_qty"),
        attempt: r.get("protective_attempt"),
        shape: ProtectionShape::from_db(r.get::<Option<String>, _>("protection_shape").as_deref()),
    }
}

/// The unprotected entry for one `client_order_id`, if it wants a stop and does
/// not have one. `None` covers every ordinary case — a manual order (no stop
/// requested), an already-protected one, and an entry the OMS has not projected
/// yet.
pub async fn wanted(pool: &PgPool, client_order_id: &str) -> Result<Option<Wanted>, sqlx::Error> {
    let row = sqlx::query(&format!("{SELECT} AND s.client_order_id = $1"))
        .bind(client_order_id)
        .fetch_optional(pool)
        .await?;
    Ok(row.as_ref().map(to_wanted))
}

/// Every entry that wants a stop and has none, oldest first, bounded by
/// [`SWEEP_LIMIT`].
///
/// `ORDER BY s.ts_submitted`: the sweep can be cut short (a full page, a
/// restart mid-pass), and a deterministic order means the same prefix is
/// attempted each time instead of whatever the planner happened to yield.
/// Oldest first, because the longest-unprotected position has been exposed
/// longest.
pub async fn all_wanted(pool: &PgPool) -> Result<Vec<Wanted>, sqlx::Error> {
    let rows = sqlx::query(&format!(
        "{SELECT} ORDER BY s.ts_submitted, s.client_order_id LIMIT $1"
    ))
    .bind(SWEEP_LIMIT)
    .fetch_all(pool)
    .await?;
    Ok(rows.iter().map(to_wanted).collect())
}

/// Forget protective orders that have just been cancelled, so the sweep can
/// re-arm the positions they were guarding.
///
/// Without this, `protective_order_id` is a one-way latch: once set, the row
/// leaves [`all_wanted`] forever, and a cancelled stop leaves a live position
/// permanently unguarded with nothing looking for it. That is tolerable only
/// while cancelling is inseparable from closing — and it stops being true the
/// moment the exit path cancels FIRST (R-BL10), because a close that then fails
/// leaves exactly that position behind.
///
/// Scoped to ids the broker actually confirmed cancelled, so an order that is
/// still resting is never un-recorded.
pub async fn clear_canceled_protection(
    pool: &PgPool,
    canceled_broker_ids: &[String],
) -> Result<u64, sqlx::Error> {
    if canceled_broker_ids.is_empty() {
        return Ok(0);
    }
    let res = sqlx::query(
        // The counter bump is inseparable from the clear: re-arming without a
        // fresh key produces a re-placement Alpaca refuses as a duplicate, and
        // the recovery path then records the CANCELLED order as protection --
        // exactly the silent-unprotected state observed on 2026-08-04.
        "UPDATE order_submissions
            SET protective_order_id = NULL,
                protective_attempt  = protective_attempt + 1,
                updated_at          = now()
          WHERE protective_order_id = ANY($1)",
    )
    .bind(canceled_broker_ids)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

/// Record the broker order that now protects this entry.
///
/// `AND protective_order_id IS NULL` makes this a one-shot: `Ok(false)` means
/// someone else — the sweep racing the fill trigger — recorded it first. The
/// caller treats that as success rather than failure, because the position IS
/// protected either way; both racers derive the same broker `client_order_id`,
/// so they are describing the same resting order.
pub async fn record_placed(
    pool: &PgPool,
    client_order_id: &str,
    broker_order_id: &str,
) -> Result<bool, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE order_submissions
            SET protective_order_id = $2, updated_at = now()
          WHERE client_order_id = $1 AND protective_order_id IS NULL",
    )
    .bind(client_order_id)
    .bind(broker_order_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() == 1)
}

/// Mark a row's protection obligation DISCHARGED, so the sweep stops
/// re-examining it.
///
/// The missing terminal state that made `F-7`'s second half possible. A row
/// leaves [`all_wanted`] permanently — which is safe only because the caller
/// must first have had the broker POSITIVELY report no position. An error, or
/// the zero a 404 maps to, is not evidence: reading "no position" from a
/// wrong symbol is exactly what hid a live unprotected position on 2026-08-04.
///
/// Idempotent, and never re-retires: `protection_retired_at IS NULL` in the
/// predicate keeps the FIRST retirement's timestamp, which is the one that says
/// when the obligation actually ended.
pub async fn retire(pool: &PgPool, client_order_id: &str) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE order_submissions
            SET protection_retired_at = now(),
                updated_at            = now()
          WHERE client_order_id = $1
            AND protection_retired_at IS NULL",
    )
    .bind(client_order_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}
