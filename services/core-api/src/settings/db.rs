//! `admin_settings` and `admin_setting_history` reads and writes (migration
//! 0029).
//!
//! A change takes [`LOCK_KEY`] for its transaction and reads the value in
//! force. Setting that same value records nothing; any other value upserts
//! the setting and adds one history row, in the same transaction. The SQL
//! knows no keys or values: callers pass a [`Known`] from the allow-list.

use chrono::{DateTime, Utc};
use contracts::admin_settings::{idea_daily_scan, Known, IDEA_DAILY_SCAN};
use sqlx::{PgPool, Row};

/// The advisory lock every change holds (an arbitrary constant, "setting",
/// unique among core-api's advisory locks).
pub const LOCK_KEY: i64 = 0x0073_6574_7469_6e67;

/// A setting's row: an admin has set it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    pub value: String,
    pub updated_by: String,
    pub updated_at: DateTime<Utc>,
}

/// The value in force: the stored one, else the default.
pub fn in_force<'a>(setting: &'a Known, stored: Option<&'a Stored>) -> &'a str {
    stored.map_or(setting.default, |s| s.value.as_str())
}

/// `key`'s row, if an admin has set it.
pub async fn get<'e>(
    e: impl sqlx::PgExecutor<'e>,
    key: &str,
) -> Result<Option<Stored>, sqlx::Error> {
    let Some(r) =
        sqlx::query("SELECT value, updated_by, updated_at FROM admin_settings WHERE key = $1")
            .bind(key)
            .fetch_optional(e)
            .await?
    else {
        return Ok(None);
    };
    Ok(Some(Stored {
        value: r.try_get("value")?,
        updated_by: r.try_get("updated_by")?,
        updated_at: r.try_get("updated_at")?,
    }))
}

/// The value in force for `setting`: the stored one, else its default.
pub async fn value_of(pool: &PgPool, setting: &Known) -> Result<String, sqlx::Error> {
    Ok(in_force(setting, get(pool, setting.key).await?.as_ref()).to_string())
}

/// Whether an admin has paused the daily idea scan. The same test as the
/// claim predicate in `ideas::db`: the stored value is `paused`.
pub async fn daily_scan_paused(pool: &PgPool) -> Result<bool, sqlx::Error> {
    Ok(get(pool, IDEA_DAILY_SCAN)
        .await?
        .is_some_and(|s| s.value == idea_daily_scan::PAUSED))
}

/// What [`set`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// The value in force before.
    pub old: String,
    /// The row after: as it was when nothing changed (`None` while the
    /// setting is still its default).
    pub stored: Option<Stored>,
    pub changed: bool,
}

/// Set `setting` to `value` as `by`. The caller has checked that the
/// setting takes `value`.
pub async fn set(
    pool: &PgPool,
    setting: &Known,
    value: &str,
    by: &str,
) -> Result<Change, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(LOCK_KEY)
        .execute(&mut *tx)
        .await?;
    let before = get(&mut *tx, setting.key).await?;
    let old = in_force(setting, before.as_ref()).to_string();
    if old == value {
        // Dropping the transaction rolls it back and releases the lock.
        return Ok(Change {
            old,
            stored: before,
            changed: false,
        });
    }
    let r = sqlx::query(
        "INSERT INTO admin_settings (key, value, updated_by) VALUES ($1, $2, $3)
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value,
           updated_by = EXCLUDED.updated_by, updated_at = now()
         RETURNING value, updated_by, updated_at",
    )
    .bind(setting.key)
    .bind(value)
    .bind(by)
    .fetch_one(&mut *tx)
    .await?;
    let stored = Stored {
        value: r.try_get("value")?,
        updated_by: r.try_get("updated_by")?,
        updated_at: r.try_get("updated_at")?,
    };
    sqlx::query(
        "INSERT INTO admin_setting_history (key, value_old, value_new, changed_by)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(setting.key)
    .bind(&old)
    .bind(value)
    .bind(by)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Change {
        old,
        stored: Some(stored),
        changed: true,
    })
}

/// One `admin_setting_history` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeRow {
    pub id: i64,
    pub key: String,
    pub value_old: String,
    pub value_new: String,
    pub changed_by: String,
    pub changed_at: DateTime<Utc>,
}

/// `key`'s changes, newest first, at most `limit`.
pub async fn history(pool: &PgPool, key: &str, limit: i64) -> Result<Vec<ChangeRow>, sqlx::Error> {
    sqlx::query(
        "SELECT id, key, value_old, value_new, changed_by, changed_at
         FROM admin_setting_history WHERE key = $1 ORDER BY id DESC LIMIT $2",
    )
    .bind(key)
    .bind(limit)
    .fetch_all(pool)
    .await?
    .iter()
    .map(|r| {
        Ok(ChangeRow {
            id: r.try_get("id")?,
            key: r.try_get("key")?,
            value_old: r.try_get("value_old")?,
            value_new: r.try_get("value_new")?,
            changed_by: r.try_get("changed_by")?,
            changed_at: r.try_get("changed_at")?,
        })
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::admin_settings::known;

    #[test]
    fn the_value_in_force_is_the_stored_one_else_the_default() {
        let k = known(IDEA_DAILY_SCAN).unwrap();
        assert_eq!(in_force(k, None), idea_daily_scan::ON);
        let s = Stored {
            value: idea_daily_scan::PAUSED.into(),
            updated_by: "op".into(),
            updated_at: Utc::now(),
        };
        assert_eq!(in_force(k, Some(&s)), idea_daily_scan::PAUSED);
    }

    #[test]
    fn the_lock_key_is_outside_hashtexts_range() {
        // `oms::db` and `strategy_registry` lock on `hashtext(..)`, an int4.
        assert!(LOCK_KEY > i64::from(i32::MAX));
        assert_ne!(LOCK_KEY, crate::followed::db::LOCK_KEY);
    }
}
