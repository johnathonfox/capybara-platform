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

use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};

/// Postgres connection parameters, each an env var with a dev-safe default.
pub struct PgConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub database: String,
}

impl PgConfig {
    /// Read connection parts from the environment.
    pub fn from_env() -> Self {
        Self {
            host: common::config::env_or("PGHOST", "localhost"),
            port: common::config::env_parse("PGPORT", 5432),
            user: common::config::env_or("PGUSER", "trading"),
            password: common::config::env_or("PGPASSWORD", "trading"),
            database: common::config::env_or("MARKETDATA_DB", "marketdata"),
        }
    }
}

/// Build sqlx connect options from the parts (no URL string, keeps the password
/// out of any logged/serialized DSN).
pub fn build_options(cfg: &PgConfig) -> PgConnectOptions {
    PgConnectOptions::new()
        .host(&cfg.host)
        .port(cfg.port)
        .username(&cfg.user)
        .password(&cfg.password)
        .database(&cfg.database)
}

/// Open a pooled connection to the configured database.
pub async fn connect(cfg: &PgConfig) -> Result<PgPool, sqlx::Error> {
    PgPoolOptions::new()
        .max_connections(common::config::env_parse("PG_POOL_MAX_CONNECTIONS", 8u32))
        .connect_with(build_options(cfg))
        .await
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_options_maps_every_part() {
        let cfg = PgConfig {
            host: "db.internal".to_string(),
            port: 6000,
            user: "someone".to_string(),
            password: "secret".to_string(),
            database: "ticks".to_string(),
        };
        let opts = build_options(&cfg);
        assert_eq!(opts.get_host(), "db.internal");
        assert_eq!(opts.get_port(), 6000);
        assert_eq!(opts.get_username(), "someone");
        assert_eq!(opts.get_database(), Some("ticks"));
    }

    // No other test in this crate asserts on `MARKETDATA_DB`, so these
    // set/remove calls don't collide with another test's value expectations.
    // Guards the collision fix: this service must default to its own database,
    // never the app DB that core-api's migrations own.
    #[test]
    fn from_env_defaults_database_to_marketdata_not_the_app_db() {
        std::env::remove_var("MARKETDATA_DB");
        assert_eq!(PgConfig::from_env().database, "marketdata");

        std::env::set_var("MARKETDATA_DB", "md_override");
        assert_eq!(PgConfig::from_env().database, "md_override");
        std::env::remove_var("MARKETDATA_DB");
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
