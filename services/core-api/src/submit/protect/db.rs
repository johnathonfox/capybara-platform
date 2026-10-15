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

/// Max INSTRUMENTS one sweep pass takes (#125). Each instrument costs one
/// orders read and one position read (plus one more pair after anything the
/// pass changes), so an unbounded set could tie the sweep up indefinitely and
/// starve the reconcile work sharing its interval. Hitting this is logged,
/// never silent.
pub const SWEEP_LIMIT: i64 = 100;

/// Max rows loaded for ONE instrument in a pass. A backstop, not a working
/// limit: rows on one instrument share their reads, so this bounds only the
/// database read and the per-row ledger work. When it bites the window
/// ROTATES rather than dropping a fixed tail ([`sweep_page`]), so no row is
/// deferred forever. Hitting it is logged and counted.
pub const SWEEP_ROWS_PER_INSTRUMENT: i64 = 500;

/// How often [`lock_instrument`] re-tries a busy lock. The sweep yields for
/// longer than this between read epochs, so a bounded waiter polling at this
/// interval always gets its turn.
pub const LOCK_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(50);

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
    /// The protective order recorded for this row, if any. The fill trigger
    /// only ever sees `None` ([`wanted`]); the sweep sees both, because a
    /// recorded order can die without anyone telling us (#76).
    pub protective_order_id: Option<String>,
}

/// The join both lookups share. An INNER join on `oms_orders`: an entry with no
/// projection row yet cannot have filled, so there is nothing to protect and
/// nothing to report — the sweep picks it up once the projection catches up.
///
/// It deliberately does NOT filter on `protective_order_id`. That filter made a
/// recorded stop a one-way latch: only the Close handler ever cleared it, so a
/// stop cancelled by panic, cancel-all or the broker left a live position
/// invisible to the sweep forever (#76). The sweep now checks a recorded order
/// against the broker instead; the fill trigger adds the filter back.
const SELECT: &str = "
    SELECT s.client_order_id, s.instrument_id, s.side, s.protective_stop_px,
           s.protective_attempt, s.protection_shape, s.protective_order_id,
           o.status, o.filled_qty, s.ts_submitted, s.protection_swept_at
      FROM order_submissions s
      JOIN oms_orders o ON o.order_id = s.client_order_id
     WHERE s.protective_stop_px IS NOT NULL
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
        protective_order_id: r.get("protective_order_id"),
    }
}

/// The unprotected entry for one `client_order_id`, if it wants a stop and does
/// not have one. `None` covers every ordinary case — a manual order (no stop
/// requested), an already-protected one, and an entry the OMS has not projected
/// yet.
pub async fn wanted(pool: &PgPool, client_order_id: &str) -> Result<Option<Wanted>, sqlx::Error> {
    let row = sqlx::query(&format!(
        "{SELECT} AND s.protective_order_id IS NULL AND s.client_order_id = $1"
    ))
    .bind(client_order_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.as_ref().map(to_wanted))
}

/// Every entry the sweep would consider, oldest first, bounded by
/// [`SWEEP_LIMIT`] rows. A flat view of the ledger for inspection and tests;
/// the sweep itself pages by instrument through [`sweep_page`] (#125).
pub async fn all_wanted(pool: &PgPool) -> Result<Vec<Wanted>, sqlx::Error> {
    let rows = sqlx::query(&format!(
        "{SELECT} ORDER BY s.ts_submitted, s.client_order_id LIMIT $1"
    ))
    .bind(SWEEP_LIMIT)
    .fetch_all(pool)
    .await?;
    Ok(rows.iter().map(to_wanted).collect())
}

/// One instrument's rows in a sweep pass, oldest first -- the order
/// [`super::plan::superseded`] expects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SweepGroup {
    pub instrument_id: String,
    pub rows: Vec<Wanted>,
    /// Rows that wanted protection but fell outside this pass's window; the
    /// rotation takes them on a later pass.
    pub deferred: i64,
}

/// A sweep pass's work, grouped by instrument (#125).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SweepPage {
    pub groups: Vec<SweepGroup>,
    /// More instruments wanted protection than the page took.
    pub truncated: bool,
}

/// The instruments the next sweep pass takes, least recently swept first, and
/// every row each one wants protected.
///
/// **Why by instrument.** Rows on one instrument share the broker state the
/// sweep reads (the symbol's orders, the position), so the pass reads it once
/// per instrument. And a page of ROWS starved: oldest-first with a row limit
/// let a long-lived instrument that kept adding entries fill the page, and a
/// new unprotected entry elsewhere could sit off it indefinitely.
///
/// **Order.** An instrument with a never-swept row leads (a new entry is
/// reached on the very next pass); then the one whose LEAST recently swept row
/// is oldest -- `min`, not `max`, so a row the last pass never got to (a busy
/// lock, a failed read, an epoch that ended mid-group; see [`mark_swept`])
/// keeps its instrument near the front; then oldest
/// entry, with `client_order_id` breaking ties because `ts_submitted` is whole
/// seconds. [`mark_swept`] after each group advances the rotation, so every
/// instrument is taken within `ceil(instruments / limit)` passes.
///
/// **Per-instrument window.** At most `rows_per_instrument` rows per
/// instrument, and the window rotates the same way: least recently swept
/// first, so an instrument that stays above the cap still has every row taken
/// within `ceil(rows / cap)` passes. Taking a fixed newest tail instead would
/// orphan the oldest rows for as long as the instrument stayed above it.
///
/// Rotating must not break [`super::plan::superseding_row`], which decides
/// which row carries the current stop level and arms first (#162). So each
/// side's newest settled row is ANCHORED into every window: with it present,
/// every older row on that side is superseded by it exactly as it would be in
/// the full set, and the anchor itself has no newer filled row anywhere. "Settled" here is `should_protect`'s rule
/// (terminal status, `filled_qty > 0`), with the terminal codes derived from
/// the OMS state machine rather than restated.
/// Every OMS status code that is terminal, for `status = ANY($n)`. Shared by
/// the sweep and the protection read (gap #1) so "settled" means one thing.
pub fn terminal_codes() -> Vec<i16> {
    (0..=i32::from(u8::MAX))
        .filter_map(|code| contracts::proto::orders::Status::try_from(code).ok())
        .filter(|s| crate::oms::status::is_terminal(*s))
        .map(|s| s as i16)
        .collect()
}

pub async fn sweep_page(
    pool: &PgPool,
    instrument_limit: i64,
    rows_per_instrument: i64,
) -> Result<SweepPage, sqlx::Error> {
    let instruments: Vec<String> = sqlx::query_scalar(
        "SELECT s.instrument_id
           FROM order_submissions s
           JOIN oms_orders o ON o.order_id = s.client_order_id
          WHERE s.protective_stop_px IS NOT NULL
            AND s.protection_retired_at IS NULL
          GROUP BY s.instrument_id
          ORDER BY bool_or(s.protection_swept_at IS NULL) DESC,
                   min(s.protection_swept_at) ASC NULLS FIRST,
                   min(s.ts_submitted), min(s.client_order_id)
          LIMIT $1",
    )
    // One past the limit, so a full page can tell "exactly full" from "more".
    .bind(instrument_limit + 1)
    .fetch_all(pool)
    .await?;
    let truncated = instruments.len() as i64 > instrument_limit;
    let instruments: Vec<String> = instruments
        .into_iter()
        .take(instrument_limit.max(0) as usize)
        .collect();
    let groups = groups_for(pool, instruments, rows_per_instrument).await?;
    Ok(SweepPage { groups, truncated })
}

/// One instrument's group, as a sweep pass would load it, outside the
/// rotation: what the fill trigger hands to the sweep's own judgement when an
/// attached entry ends part filled (`F-26`). `None` when nothing on it wants
/// protection.
pub async fn sweep_group(
    pool: &PgPool,
    instrument_id: &str,
    rows_per_instrument: i64,
) -> Result<Option<SweepGroup>, sqlx::Error> {
    let groups = groups_for(pool, vec![instrument_id.to_string()], rows_per_instrument).await?;
    Ok(groups.into_iter().find(|g| !g.rows.is_empty()))
}

/// `F-37`. The instrument and status the OMS projection holds for `order_id`,
/// any origin: a bracket leg the broker minted is an EXTERNAL row. `None`
/// when the OMS has not seen it.
pub async fn order_brief(
    pool: &PgPool,
    order_id: &str,
) -> Result<Option<(String, i16)>, sqlx::Error> {
    let row = sqlx::query("SELECT instrument_id, status FROM oms_orders WHERE order_id = $1")
        .bind(order_id)
        .fetch_optional(pool)
        .await?;
    Ok(row.map(|r| (r.get("instrument_id"), r.get("status"))))
}

/// Each of `instruments`' windows of rows (see [`sweep_page`]), in that order.
async fn groups_for(
    pool: &PgPool,
    instruments: Vec<String>,
    rows_per_instrument: i64,
) -> Result<Vec<SweepGroup>, sqlx::Error> {
    let terminal = terminal_codes();

    // The window, returned oldest first. `take_rank` puts each side's newest
    // settled row first (the anchors), then least recently swept.
    let rows = sqlx::query(&format!(
        "WITH wanted AS (
            SELECT w.*, (w.status = ANY($3) AND w.filled_qty > 0) AS settled
              FROM ({SELECT} AND s.instrument_id = ANY($1)) w
         ), anchored AS (
            SELECT a.*,
                   row_number() OVER (
                       PARTITION BY a.instrument_id, a.side, a.settled
                       ORDER BY a.ts_submitted DESC, a.client_order_id DESC) AS side_rank,
                   count(*) OVER (PARTITION BY a.instrument_id) AS total
              FROM wanted a
         ), ranked AS (
            SELECT r.*,
                   row_number() OVER (
                       PARTITION BY r.instrument_id
                       ORDER BY (r.settled AND r.side_rank = 1) DESC,
                                r.protection_swept_at ASC NULLS FIRST,
                                r.ts_submitted, r.client_order_id) AS take_rank
              FROM anchored r
         )
         SELECT * FROM ranked
          WHERE take_rank <= $2
          ORDER BY ts_submitted, client_order_id"
    ))
    .bind(&instruments)
    .bind(rows_per_instrument.max(2))
    .bind(&terminal)
    .fetch_all(pool)
    .await?;

    let mut groups: Vec<SweepGroup> = instruments
        .into_iter()
        .map(|instrument_id| SweepGroup {
            instrument_id,
            rows: Vec::new(),
            deferred: 0,
        })
        .collect();
    for r in &rows {
        let w = to_wanted(r);
        let total: i64 = r.get("total");
        if let Some(g) = groups
            .iter_mut()
            .find(|g| g.instrument_id == w.instrument_id)
        {
            g.rows.push(w);
            g.deferred = total;
        }
    }
    for g in &mut groups {
        g.deferred -= g.rows.len() as i64;
    }
    Ok(groups)
}

/// Stamp these rows as swept now, moving their instrument to the back of the
/// rotation. Only the rows the pass actually loaded: an entry written after
/// the page was read keeps its NULL and leads the next pass.
///
/// Bookkeeping, deliberately not `updated_at`: nothing about the row's
/// protection changed.
pub async fn mark_swept(pool: &PgPool, rows: &[Wanted]) -> Result<u64, sqlx::Error> {
    if rows.is_empty() {
        return Ok(0);
    }
    let ids: Vec<&str> = rows.iter().map(|w| w.client_order_id.as_str()).collect();
    let res = sqlx::query(
        "UPDATE order_submissions SET protection_swept_at = now()
          WHERE client_order_id = ANY($1)",
    )
    .bind(&ids)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

/// Forget protective orders that have just been cancelled, so the sweep can
/// re-arm the positions they were guarding.
///
/// The Close path's prompt half. The sweep would also find the dead stop on its
/// next pass (#76, [`clear_dead_protection`]), but clearing here re-arms without
/// waiting for it -- which matters because the exit path cancels FIRST
/// (R-BL10), so a close that then fails leaves exactly that position behind.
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

/// Un-record ONE row's protective order that the broker no longer holds live,
/// and move the row to a fresh key attempt (#76).
///
/// Guarded on the exact id, so a concurrent writer that already cleared or
/// replaced it is left alone: `Ok(None)` means "someone else moved first",
/// and the caller retries next pass rather than placing on a stale attempt.
/// `Ok(Some(attempt))` is the row's NEW attempt, read back from the update
/// rather than derived from a snapshot that may be a sweep-length old.
pub async fn clear_dead_protection(
    pool: &PgPool,
    client_order_id: &str,
    dead_broker_order_id: &str,
) -> Result<Option<i32>, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE order_submissions
            SET protective_order_id = NULL,
                protective_attempt  = protective_attempt + 1,
                updated_at          = now()
          WHERE client_order_id = $1 AND protective_order_id = $2
      RETURNING protective_attempt",
    )
    .bind(client_order_id)
    .bind(dead_broker_order_id)
    .fetch_optional(pool)
    .await
}

/// Advisory-lock namespace for "someone is changing what protects or closes
/// this instrument". The two-key form keeps it out of the single-key space the
/// OMS and registry locks use.
const INSTRUMENT_LOCK_NS: i32 = 0x5052_4f54; // "PROT"

/// Held while protection is placed, and while a Close cancels and sends its
/// order, so neither can act on a position read the other has invalidated
/// (#79). Released when dropped (the transaction rolls back).
pub type InstrumentLock = sqlx::Transaction<'static, sqlx::Postgres>;

/// Take the instrument lock if it is free, without waiting. `Ok(None)` means a
/// Close (or another placement) holds it: the sweep skips the row this pass
/// rather than stalling behind a broker call.
pub async fn try_lock_instrument(
    pool: &PgPool,
    instrument_id: &str,
) -> Result<Option<InstrumentLock>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let got: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1, hashtext($2))")
        .bind(INSTRUMENT_LOCK_NS)
        .bind(instrument_id)
        .fetch_one(&mut *tx)
        .await?;
    Ok(got.then_some(tx))
}

/// Take the instrument lock, waiting up to `wait` for a placement in progress
/// to finish. `Ok(None)` on timeout. Polls the non-blocking form, and bounds
/// each attempt by the remaining time too, so the wait holds even when the
/// pool is saturated and acquiring a connection would otherwise block for the
/// pool's own (much longer) acquire timeout.
pub async fn lock_instrument(
    pool: &PgPool,
    instrument_id: &str,
    wait: std::time::Duration,
) -> Result<Option<InstrumentLock>, sqlx::Error> {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, try_lock_instrument(pool, instrument_id)).await {
            Ok(Ok(Some(lock))) => return Ok(Some(lock)),
            Ok(Ok(None)) => {}
            Ok(Err(e)) => return Err(e),
            Err(_elapsed) => return Ok(None),
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(None);
        }
        tokio::time::sleep(LOCK_POLL_INTERVAL).await;
    }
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
