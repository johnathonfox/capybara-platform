//! The followed equities (DECISIONS 23) as the batch jobs see them: which
//! `SYM.US` equities outside the registry the platform keeps history for, and
//! the history loader's state for each (#257).
//!
//! core-api owns the set. `followed_equities` is its table (migrations 0026
//! and 0027) in the trading database, and only an admin or a brief adds to
//! it. `backfill` and `gap-stats` reach that database with the `PG*`
//! credentials they already hold for the market-data one: `PGDATABASE` names
//! it, `MARKETDATA_DB` the other, on the same server and user. So reading the
//! set needs no new secret, grant or network path.
//!
//! Nothing here follows or unfollows. The one column a batch job writes is
//! `history_state`, and only through the loader's three transitions:
//!
//! - `none` → `loading`: [`claim_missing`], which also re-takes a `loading`
//!   claim older than the loader's deadline (a run that died mid-load);
//! - `loading` → `loaded`: [`mark_loaded`];
//! - `loading` → `none`: [`mark_failed`], counting the failure, so the next
//!   run retries.

use std::time::Duration;

use contracts::followed::history_state;
use contracts::registry::{AssetClass, Registry};
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};

/// The trading database, from the same variables core-api reads.
pub fn trading_options() -> PgConnectOptions {
    PgConnectOptions::new()
        .host(&common::config::env_or("PGHOST", "localhost"))
        .port(common::config::env_parse("PGPORT", 5432))
        .username(&common::config::env_or("PGUSER", "trading"))
        .password(&common::config::env_or("PGPASSWORD", "trading"))
        .database(&common::config::env_or("PGDATABASE", "trading"))
}

/// A small pool: a batch job reads the set once and writes a few states.
pub async fn connect() -> Result<PgPool, sqlx::Error> {
    PgPoolOptions::new()
        .max_connections(2)
        .acquire_timeout(Duration::from_secs(10))
        .connect_with(trading_options())
        .await
}

/// Whether `id` is an equity the set may hold: a `SYM.US` id outside the
/// registry. A registry instrument is loaded as one already, and crypto is
/// never followed. The table's CHECK and core-api's follow rule should make
/// anything else impossible; the jobs still refuse to put it in a vendor URL.
pub fn is_followable(registry: &Registry, id: &str) -> bool {
    registry.get(id).is_none()
        && registry
            .instrument(id)
            .is_some_and(|i| i.asset_class == AssetClass::UsEquity)
}

/// The equities a run covers: the registry's US equities in registry order,
/// then the followed set in its own order, each once. A followed id that is
/// not [`is_followable`] is left out.
pub fn equities(registry: &Registry, followed: &[String]) -> Vec<String> {
    let mut out: Vec<String> = registry
        .iter()
        .filter(|i| i.asset_class == AssetClass::UsEquity)
        .map(|i| i.id.clone())
        .collect();
    for id in followed {
        if is_followable(registry, id) && !out.contains(id) {
            out.push(id.clone());
        }
    }
    out
}

/// Every followed equity, oldest follow first.
pub async fn followed_ids(pool: &PgPool) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT instrument_id FROM followed_equities ORDER BY followed_at, instrument_id",
    )
    .fetch_all(pool)
    .await
}

/// Claim up to `max` equities whose history is missing, oldest follow first,
/// and mark each `loading`: those still `none`, and those left `loading` for
/// longer than `stale_after` by a run that died. Two runs never claim the
/// same equity (`SKIP LOCKED`), and a fresh claim is never taken again.
pub async fn claim_missing(
    pool: &PgPool,
    max: i64,
    stale_after: Duration,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "WITH picked AS (
             SELECT instrument_id, followed_at FROM followed_equities
             WHERE history_state = $3
                OR (history_state = $4
                    AND (history_state_at IS NULL
                         OR history_state_at < now() - $2::bigint * interval '1 second'))
             ORDER BY followed_at, instrument_id
             LIMIT $1
             FOR UPDATE SKIP LOCKED),
         claimed AS (
             UPDATE followed_equities f
             SET history_state = $4, history_state_at = now()
             FROM picked p
             WHERE f.instrument_id = p.instrument_id
             RETURNING f.instrument_id, p.followed_at)
         SELECT instrument_id FROM claimed ORDER BY followed_at, instrument_id",
    )
    .bind(max)
    .bind(stale_after.as_secs() as i64)
    .bind(history_state::NONE)
    .bind(history_state::LOADING)
    .fetch_all(pool)
    .await
}

/// `loading` → `loaded`. `false` when `id` is no longer `loading` (it was
/// unfollowed mid-load, or another run re-took a stale claim): nothing is
/// changed then.
pub async fn mark_loaded(pool: &PgPool, id: &str) -> Result<bool, sqlx::Error> {
    move_from_loading(pool, id, history_state::LOADED, false).await
}

/// `loading` → `none`, counting one failure, so the next run retries it.
/// `false` as for [`mark_loaded`].
pub async fn mark_failed(pool: &PgPool, id: &str) -> Result<bool, sqlx::Error> {
    move_from_loading(pool, id, history_state::NONE, true).await
}

async fn move_from_loading(
    pool: &PgPool,
    id: &str,
    to: &str,
    failed: bool,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE followed_equities
         SET history_state = $2, history_state_at = now(),
             history_failures = history_failures + CASE WHEN $3 THEN 1 ELSE 0 END
         WHERE instrument_id = $1 AND history_state = $4",
    )
    .bind(id)
    .bind(to)
    .bind(failed)
    .bind(history_state::LOADING)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() == 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_followed_equity_is_a_stock_outside_the_registry() {
        let r = Registry::load_default().unwrap();
        assert!(is_followable(&r, "NVDA.US"));
        assert!(is_followable(&r, "BRK.B.US"));
        assert!(!is_followable(&r, "AAPL.US"), "already in the registry");
        assert!(!is_followable(&r, "BTC-USD.X"), "crypto");
        assert!(!is_followable(&r, "BTCUSD.US"), "a crypto pair's symbol");
        for bad in ["NVDA", "nvda.US", "", "TOOLONGSYMBOL.US"] {
            assert!(!is_followable(&r, bad), "{bad:?}");
        }
    }

    /// The registry's equities first, as `--equities` always ran them, then
    /// the followed set; a duplicate or a malformed row is dropped, never put
    /// in a vendor URL.
    #[test]
    fn a_run_covers_the_registry_equities_then_the_followed_set() {
        let r = Registry::load_default().unwrap();
        let registry_only = equities(&r, &[]);
        assert!(!registry_only.is_empty());
        assert!(registry_only.iter().all(|id| r.get(id).is_some()));

        let both = equities(
            &r,
            &ids(&["NVDA.US", "AAPL.US", "NVDA.US", "BTC-USD.X", "x", "TSLA.US"]),
        );
        assert_eq!(&both[..registry_only.len()], &registry_only[..]);
        assert_eq!(
            &both[registry_only.len()..],
            &ids(&["NVDA.US", "TSLA.US"])[..]
        );
    }
}
