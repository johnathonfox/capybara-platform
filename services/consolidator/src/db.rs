//! Postgres/TimescaleDB connection wiring for the market-data sink. Connection
//! parts come from discrete env vars (no password baked into a URL string).
//!
//! The database name comes from `MARKETDATA_DB` (default `marketdata`), NOT the
//! shared `PGDATABASE` (which the app services set to `trading`). The market
//! data lives in its own database because `run_migrations` below applies this
//! service's own `sqlx::migrate!` set: sqlx tracks every migration in one
//! `_sqlx_migrations` table per database, so sharing the `trading` DB with
//! core-api (which owns migrations 1..N there) fails at startup with "migration
//! X was previously applied but is missing in the resolved migrations". A
//! dedicated database gives this service its own migration ledger.
//!
//! `PgConfig`/`build_options`/`connect` are thin re-exports of the shared
//! `marketdata-store` crate (see
//! `docs/superpowers/plans/2026-07-23-timescale-hardening.md` Task 1) — this
//! module used to duplicate that read-side connection logic byte for byte
//! with `services/agent-runner/src/factory/bars.rs` and
//! `tools/backtester/src/timescale_bars.rs`. `run_migrations` and
//! `ensure_database` below are write-specific (only the consolidator, as the
//! sole writer, provisions the database and owns its migrations) and stay
//! local to this service.

use std::time::Duration;

use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};

pub use marketdata_store::{build_options, connect, PgConfig};

/// Starting delay for the connect-with-backoff loop in `main` (see
/// `backoff_delay`).
const BACKOFF_BASE: Duration = Duration::from_secs(1);

/// Upper bound on the connect-with-backoff delay: retries never go quiet for
/// longer than this even after many consecutive failures (e.g. Postgres down
/// for hours) — the writer must keep trying, never permanently disable.
const BACKOFF_MAX: Duration = Duration::from_secs(30);

/// Delay before retry `attempt` (0-indexed) of the Timescale writer connect
/// loop in `main`. Exponential growth from `BACKOFF_BASE`, capped at
/// `BACKOFF_MAX`. Deterministic — no jitter — so it's unit-testable; the
/// shift is clamped before computing `BACKOFF_BASE * 2^shift` so arbitrarily
/// large `attempt` values (the loop runs forever) can't overflow `Duration`.
pub fn backoff_delay(attempt: u32) -> Duration {
    let shift = attempt.min(5); // 1s * 2^5 = 32s already exceeds the 30s cap.
    let scaled = BACKOFF_BASE * (1u32 << shift);
    scaled.min(BACKOFF_MAX)
}

/// Ensure the configured market-data database exists, creating it if absent.
///
/// The consolidator owns this database — it is the sole writer and runs the
/// migrations — so it provisions it too. The k8s Postgres image only
/// auto-creates `POSTGRES_DB` (the app DB `trading`); the market-data DB has no
/// other creator, so without this a fresh cluster bring-up would fail startup
/// with "database \"marketdata\" does not exist". A single successful connect
/// to the target is the common (already-exists) path; otherwise we connect to
/// the `postgres` maintenance database with the same credentials and issue
/// `CREATE DATABASE`. Idempotent: a concurrent creator winning the race
/// (SQLSTATE `42P04`, duplicate_database) is treated as success.
///
/// A connection failure to the maintenance DB (e.g. Postgres down) surfaces as
/// `Err` — the caller logs it and continues to `connect`, which then reports
/// the same unreachable-Postgres outcome and disables the writer, matching the
/// service's "serve health even without a database" boot philosophy.
pub async fn ensure_database(cfg: &PgConfig) -> Result<(), sqlx::Error> {
    // Fast path: if the database already exists, a plain connect succeeds and
    // no admin privileges are exercised.
    if PgPoolOptions::new()
        .max_connections(1)
        .connect_with(build_options(cfg))
        .await
        .is_ok()
    {
        return Ok(());
    }

    // Target missing (or server unreachable): connect to the maintenance DB to
    // create it. If the server is genuinely down this also errors and the
    // caller falls through to `connect`'s identical handling.
    let admin_options = PgConnectOptions::new()
        .host(&cfg.host)
        .port(cfg.port)
        .username(&cfg.user)
        .password(&cfg.password)
        .database("postgres");
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(admin_options)
        .await?;

    // CREATE DATABASE cannot be parameterized or run in a transaction. The name
    // is an internal env value, never user input, but quote it as an identifier
    // defensively (double any embedded quote).
    let quoted = cfg.database.replace('"', "\"\"");
    let statement = format!("CREATE DATABASE \"{quoted}\"");
    match sqlx::query(&statement).execute(&admin).await {
        Ok(_) => Ok(()),
        // duplicate_database: a concurrent creator won — the DB now exists.
        Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some("42P04") => Ok(()),
        Err(error) => Err(error),
    }
}

/// Apply all embedded migrations (idempotent). Runs on service startup before
/// any consumer, so the tables exist before the first insert.
pub async fn run_migrations(pool: &PgPool) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!("./migrations").run(pool).await
}

// `build_options_maps_every_part` and
// `from_env_defaults_database_to_marketdata_not_the_app_db` used to live
// here, duplicated across all three readers; they now live once in
// `crates/marketdata-store/src/lib.rs`, which this module re-exports
// `PgConfig`/`build_options`/`connect` from unchanged.

#[cfg(test)]
mod backoff_tests {
    use super::*;

    #[test]
    fn backoff_delay_grows_exponentially_then_caps() {
        assert_eq!(backoff_delay(0), Duration::from_secs(1));
        assert_eq!(backoff_delay(1), Duration::from_secs(2));
        assert_eq!(backoff_delay(2), Duration::from_secs(4));
        assert_eq!(backoff_delay(3), Duration::from_secs(8));
        assert_eq!(backoff_delay(4), Duration::from_secs(16));
        assert_eq!(backoff_delay(5), Duration::from_secs(30)); // capped
        assert_eq!(backoff_delay(6), Duration::from_secs(30)); // stays capped
        assert_eq!(backoff_delay(100), Duration::from_secs(30)); // never disables/overflows
    }
}

/// Postgres-gated (`#[ignore]`): exercises `ensure_database` against a REAL
/// Postgres using a throwaway database name it creates and drops. Run with the
/// standard dev credentials pointed at the local instance, e.g.:
/// `PGHOST=localhost PGUSER=trading PGPASSWORD=trading \
///   cargo test -p consolidator --lib db::pg_ensure_tests -- --ignored`
#[cfg(test)]
mod pg_ensure_tests {
    use super::*;

    fn cfg(database: &str) -> PgConfig {
        PgConfig {
            host: common::config::env_or("PGHOST", "localhost"),
            port: common::config::env_parse("PGPORT", 5432),
            user: common::config::env_or("PGUSER", "trading"),
            password: common::config::env_or("PGPASSWORD", "trading"),
            database: database.to_string(),
        }
    }

    /// DROP DATABASE ... WITH (FORCE) (pg13+) so a lingering pooled connection
    /// from a prior run can't block cleanup.
    async fn drop_database(target: &PgConfig) {
        let admin_options = PgConnectOptions::new()
            .host(&target.host)
            .port(target.port)
            .username(&target.user)
            .password(&target.password)
            .database("postgres");
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(admin_options)
            .await
            .unwrap();
        let quoted = target.database.replace('"', "\"\"");
        sqlx::query(&format!(
            "DROP DATABASE IF EXISTS \"{quoted}\" WITH (FORCE)"
        ))
        .execute(&admin)
        .await
        .unwrap();
    }

    #[tokio::test]
    #[ignore]
    async fn ensure_database_creates_missing_then_is_idempotent() {
        let target = cfg("marketdata_ensure_it");
        drop_database(&target).await; // start clean

        // Missing -> created, and the created DB is connectable.
        ensure_database(&target).await.unwrap();
        let pool = connect(&target).await.unwrap();
        pool.close().await;

        // Second call takes the fast path and is a no-op success.
        ensure_database(&target).await.unwrap();

        drop_database(&target).await;
    }
}
