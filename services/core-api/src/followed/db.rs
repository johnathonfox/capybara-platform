//! `followed_equities` reads and writes (migration 0026), and the checks
//! that keep an equity followed while anything still holds it.
//!
//! Every write takes [`LOCK_KEY`] for its transaction, so two follows cannot
//! both pass the cap and a follow cannot race an unfollow of the same id.
//! A brief that follows its equity (#258) takes the same lock.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use contracts::followed::held_by;
use contracts::proto::orders::Status;
use rust_decimal::Decimal;
use sqlx::{PgConnection, PgPool, Row};

/// The advisory lock every write to the set holds (an arbitrary constant,
/// unique among core-api's advisory locks).
pub const LOCK_KEY: i64 = 0x666f_6c6c_6f77;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowedRow {
    pub instrument_id: String,
    pub followed_by: String,
    pub reason: String,
    pub followed_at: DateTime<Utc>,
    pub history_state: String,
}

const COLS: &str = "instrument_id, followed_by, reason, followed_at, history_state";

fn row(r: &sqlx::postgres::PgRow) -> Result<FollowedRow, sqlx::Error> {
    Ok(FollowedRow {
        instrument_id: r.try_get("instrument_id")?,
        followed_by: r.try_get("followed_by")?,
        reason: r.try_get("reason")?,
        followed_at: r.try_get("followed_at")?,
        history_state: r.try_get("history_state")?,
    })
}

/// The whole set, oldest first. It is capped (20 by default), so it is
/// never paged.
pub async fn list(pool: &PgPool) -> Result<Vec<FollowedRow>, sqlx::Error> {
    sqlx::query(&format!(
        "SELECT {COLS} FROM followed_equities ORDER BY followed_at, instrument_id"
    ))
    .fetch_all(pool)
    .await?
    .iter()
    .map(row)
    .collect()
}

/// `instrument_id` → history state, for marking search hits.
pub async fn states(pool: &PgPool) -> Result<HashMap<String, String>, sqlx::Error> {
    Ok(list(pool)
        .await?
        .into_iter()
        .map(|r| (r.instrument_id, r.history_state))
        .collect())
}

pub async fn get(pool: &PgPool, id: &str) -> Result<Option<FollowedRow>, sqlx::Error> {
    sqlx::query(&format!(
        "SELECT {COLS} FROM followed_equities WHERE instrument_id = $1"
    ))
    .bind(id)
    .fetch_optional(pool)
    .await?
    .as_ref()
    .map(row)
    .transpose()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Follow {
    New,
    /// Already followed; nothing changed.
    Existing,
    /// The set already holds `cap` equities.
    CapReached(i64),
}

/// Follow `id` unless the set is at `cap`. Idempotent: an id already in the
/// set is [`Follow::Existing`] and is not counted twice.
pub async fn follow(
    pool: &PgPool,
    id: &str,
    by: &str,
    reason: &str,
    cap: u32,
) -> Result<Follow, sqlx::Error> {
    let mut tx = pool.begin().await?;
    lock(&mut tx).await?;
    let outcome = follow_locked(&mut tx, id, by, reason, cap).await?;
    if outcome == Follow::New {
        tx.commit().await?;
    }
    Ok(outcome)
}

/// Take the set's write lock for `conn`'s transaction. A caller that follows
/// inside a transaction of its own (a brief, #258) takes it there, so its own
/// writes and the follow are one decision against an unfollow.
pub async fn lock(conn: &mut PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(LOCK_KEY)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// [`follow`]'s check and insert, on a transaction that already holds
/// [`lock`]. Commits nothing: the caller decides.
pub async fn follow_locked(
    conn: &mut PgConnection,
    id: &str,
    by: &str,
    reason: &str,
    cap: u32,
) -> Result<Follow, sqlx::Error> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM followed_equities WHERE instrument_id = $1)",
    )
    .bind(id)
    .fetch_one(&mut *conn)
    .await?;
    if exists {
        return Ok(Follow::Existing);
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM followed_equities")
        .fetch_one(&mut *conn)
        .await?;
    if count >= i64::from(cap) {
        return Ok(Follow::CapReached(count));
    }
    sqlx::query(
        "INSERT INTO followed_equities (instrument_id, followed_by, reason) VALUES ($1, $2, $3)",
    )
    .bind(id)
    .bind(by)
    .bind(reason)
    .execute(&mut *conn)
    .await?;
    Ok(Follow::New)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unfollow {
    Done,
    NotFollowed,
    /// What still holds it ([`held_by`] constants).
    Held(Vec<&'static str>),
}

/// Unfollow `id` unless something still holds it: an open brief, an
/// approved or active strategy version trading it, a ledger position, or a
/// working order. The checks and the delete share the follow lock, so a
/// brief following the same id cannot land between them.
pub async fn unfollow(pool: &PgPool, id: &str) -> Result<Unfollow, sqlx::Error> {
    let mut tx = pool.begin().await?;
    lock(&mut tx).await?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM followed_equities WHERE instrument_id = $1)",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if !exists {
        return Ok(Unfollow::NotFollowed);
    }
    let held = holders(pool, id).await?;
    if !held.is_empty() {
        return Ok(Unfollow::Held(held));
    }
    sqlx::query("DELETE FROM followed_equities WHERE instrument_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Unfollow::Done)
}

/// Everything that still holds `id`, in [`held_by`] order. Empty: nothing.
pub async fn holders(pool: &PgPool, id: &str) -> Result<Vec<&'static str>, sqlx::Error> {
    let mut held = Vec::new();
    let open_brief: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM strategy_briefs
                        WHERE instrument_id = $1 AND status IN ('queued', 'authoring'))",
    )
    .bind(id)
    .fetch_one(pool)
    .await?;
    if open_brief {
        held.push(held_by::OPEN_BRIEF);
    }
    // A spec's static universe is `{"asset_class": .., "symbols": [ids]}`
    // (`contracts::spec::UniverseStatic`). Approved (status 1), or the
    // version an admin activated, whatever its status.
    let strategy: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM strategies s
             WHERE s.spec -> 'universe' -> 'symbols' @> jsonb_build_array($1::text)
               AND (s.status = 1
                    OR EXISTS (SELECT 1 FROM strategy_active_versions a
                               WHERE a.id = s.id AND a.version = s.version)))",
    )
    .bind(id)
    .fetch_one(pool)
    .await?;
    if strategy {
        held.push(held_by::STRATEGY);
    }
    if crate::submit::db::net_position(pool, id).await? != Decimal::ZERO {
        held.push(held_by::POSITION);
    }
    let statuses: Vec<i16> =
        sqlx::query_scalar("SELECT DISTINCT status FROM oms_orders WHERE instrument_id = $1")
            .bind(id)
            .fetch_all(pool)
            .await?;
    if statuses.into_iter().any(working) {
        held.push(held_by::OPEN_ORDER);
    }
    Ok(held)
}

/// Whether an `oms_orders.status` is still working, by the OMS's own
/// terminal rule. A code this build does not know counts as working: the
/// check fails closed.
fn working(status: i16) -> bool {
    match Status::try_from(i32::from(status)) {
        Ok(s) => !crate::oms::status::is_terminal(s),
        Err(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_working_order_is_one_the_oms_has_not_ended() {
        for s in [Status::New, Status::Accepted, Status::PartiallyFilled] {
            assert!(working(s as i16), "{s:?}");
        }
        for s in [
            Status::Filled,
            Status::Canceled,
            Status::Rejected,
            Status::Expired,
        ] {
            assert!(!working(s as i16), "{s:?}");
        }
        assert!(working(99), "an unknown code fails closed");
    }
}
