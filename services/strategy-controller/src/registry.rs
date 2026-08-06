//! Reading the registry: which strategies the operator has activated.
//!
//! Read-only, deliberately. This component's whole job is to make the cluster
//! match the registry; if it could also write the registry, "the registry is
//! the source of truth" would stop being true.

use sqlx::{postgres::PgPoolOptions, PgPool, Row};

/// Connect using the same discrete `PG*` parts every other service uses (never
/// a password embedded in a URL — mirrors `core_api::oms::db`).
pub async fn connect() -> Result<PgPool, sqlx::Error> {
    let opts = sqlx::postgres::PgConnectOptions::new()
        .host(&common::config::env_or("PGHOST", "localhost"))
        .port(common::config::env_parse("PGPORT", 5432))
        .username(&common::config::env_or("PGUSER", "trading"))
        .password(&common::config::env_or("PGPASSWORD", "trading"))
        .database(&common::config::env_or("PGDATABASE", "trading"));
    PgPoolOptions::new()
        .max_connections(common::config::env_parse("PG_POOL_MAX_CONNECTIONS", 4u32))
        .connect_with(opts)
        .await
}

/// Every strategy id with an active version, sorted.
///
/// `strategy_active_versions` holds only *current* state — a row exists exactly
/// while a strategy is activated, and deactivation removes it — so its key set
/// is precisely "should have a runner". Sorted so an interrupted reconcile pass
/// attempts the same prefix each time rather than whatever the planner happened
/// to yield.
pub async fn active_strategy_ids(pool: &PgPool) -> Result<Vec<String>, sqlx::Error> {
    let rows = sqlx::query("SELECT id FROM strategy_active_versions ORDER BY id")
        .fetch_all(pool)
        .await?;
    Ok(rows.iter().map(|r| r.get::<String, _>("id")).collect())
}
