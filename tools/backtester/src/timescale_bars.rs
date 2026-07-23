//! Async Timescale-backed bar fetch — an alternative to `bars::NdjsonBarSource`
//! for driving the backtester off the live `md_bars_1m` hypertable instead of
//! a captured NDJSON file. Deliberately NOT an impl of the `BarSource` trait
//! (`bars.rs`): that trait is synchronous, and wrapping this in `block_on`
//! would be the wrong shape for an already-async caller. Instead this is a
//! plain async fn `main.rs` awaits directly under `#[tokio::main]`, then
//! feeds the resulting `Vec<spec_engine::Bar>` straight into the existing
//! `run_backtest(spec, &[Bar], cfg)` slice API — no other code path changes.
//!
//! Mirrors `services/agent-runner/src/factory/bars.rs::fetch_bars` (same
//! query shape, same `PgConfig` env-var shape). Duplicated rather than
//! shared because that module is private to the `agent-runner` service —
//! the same cross-crate pattern that module's own header documents.
//!
//! The database name comes from `MARKETDATA_DB` (default `marketdata`), NOT
//! the shared `PGDATABASE` (which app services set to `trading`) — market
//! data lives in its own database (CLAUDE.md, docs/legacy lessons).

use rust_decimal::Decimal;
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use sqlx::Row;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum TimescaleBarsError {
    #[error("connecting to timescale: {0}")]
    Connect(#[source] sqlx::Error),
    #[error("querying md_bars_1m: {0}")]
    Query(#[source] sqlx::Error),
    #[error("reading bar row: {0}")]
    Row(#[source] sqlx::Error),
}

pub struct PgConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub database: String,
}

impl PgConfig {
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

pub fn build_options(cfg: &PgConfig) -> PgConnectOptions {
    PgConnectOptions::new()
        .host(&cfg.host)
        .port(cfg.port)
        .username(&cfg.user)
        .password(&cfg.password)
        .database(&cfg.database)
}

pub async fn connect(cfg: &PgConfig) -> Result<PgPool, TimescaleBarsError> {
    PgPoolOptions::new()
        .max_connections(common::config::env_parse("PG_POOL_MAX_CONNECTIONS", 8u32))
        .connect_with(build_options(cfg))
        .await
        .map_err(TimescaleBarsError::Connect)
}

/// Fetches 1m bars for `instrument_id`/`span` in `[from_ns, to_ns)`, ordered
/// by `ts_open_ns`. No rows -> `Ok(vec![])` (an empty backtest input, not an
/// error — the caller decides what an empty range means).
pub async fn fetch_bars(
    pool: &PgPool,
    instrument_id: &str,
    span: &str,
    from_ns: i64,
    to_ns: i64,
) -> Result<Vec<spec_engine::Bar>, TimescaleBarsError> {
    let rows = sqlx::query(
        "SELECT ts_open_ns, open, high, low, close, volume FROM md_bars_1m \
         WHERE instrument_id = $1 AND span = $2 AND ts_open_ns >= $3 AND ts_open_ns < $4 \
         ORDER BY ts_open_ns",
    )
    .bind(instrument_id)
    .bind(span)
    .bind(from_ns)
    .bind(to_ns)
    .fetch_all(pool)
    .await
    .map_err(TimescaleBarsError::Query)?;

    let mut bars = Vec::with_capacity(rows.len());
    for row in &rows {
        let ts_ns: i64 = row.try_get("ts_open_ns").map_err(TimescaleBarsError::Row)?;
        let open: Decimal = row.try_get("open").map_err(TimescaleBarsError::Row)?;
        let high: Decimal = row.try_get("high").map_err(TimescaleBarsError::Row)?;
        let low: Decimal = row.try_get("low").map_err(TimescaleBarsError::Row)?;
        let close: Decimal = row.try_get("close").map_err(TimescaleBarsError::Row)?;
        let volume: Option<Decimal> = row.try_get("volume").map_err(TimescaleBarsError::Row)?;
        bars.push(spec_engine::Bar {
            ts_ns,
            open,
            high,
            low,
            close,
            volume: volume.unwrap_or(Decimal::ZERO),
        });
    }
    Ok(bars)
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
    #[test]
    fn from_env_defaults_database_to_marketdata_not_the_app_db() {
        std::env::remove_var("MARKETDATA_DB");
        assert_eq!(PgConfig::from_env().database, "marketdata");

        std::env::set_var("MARKETDATA_DB", "md_override");
        assert_eq!(PgConfig::from_env().database, "md_override");
        std::env::remove_var("MARKETDATA_DB");
    }
}

/// Postgres-gated (`#[ignore]`): a REAL `md_bars_1m` table, created as a
/// PLAIN table (not a hypertable) — the throwaway test Postgres doesn't need
/// TimescaleDB's extension since `fetch_bars` only issues a plain `SELECT`.
/// Run with a Postgres (or TimescaleDB) container up:
/// `TIMESCALE_TEST_URL=postgres://trading:trading@localhost:5432/marketdata \
///   cargo test -p backtester --lib timescale_bars -- --ignored`
#[cfg(test)]
mod postgres_tests {
    use super::*;
    use sqlx::postgres::PgPoolOptions;
    use sqlx::types::chrono::{DateTime, Utc};

    async fn pool() -> PgPool {
        let url = std::env::var("TIMESCALE_TEST_URL").expect("TIMESCALE_TEST_URL");
        let pool = PgPoolOptions::new().connect(&url).await.unwrap();
        ensure_md_bars_1m_table(&pool).await;
        pool
    }

    /// `CREATE TABLE IF NOT EXISTS` is NOT safe against concurrent callers in
    /// Postgres — two sessions can both pass the existence check before
    /// either commits, and the loser gets a duplicate-key error on
    /// `pg_type` (SQLSTATE `23505`) instead of a clean no-op. `cargo test`
    /// runs `#[ignore]`d tests in parallel by default, and other test files
    /// (`agent-runner`'s `factory::bars` postgres tests, the consolidator
    /// migration IT) may create this same table against the same database,
    /// so swallow exactly that race outcome.
    async fn ensure_md_bars_1m_table(pool: &PgPool) {
        let result = sqlx::query(
            "CREATE TABLE IF NOT EXISTS md_bars_1m ( \
                ts_open timestamptz NOT NULL, \
                instrument_id text NOT NULL, \
                span text NOT NULL, \
                source smallint NOT NULL, \
                ts_open_ns bigint NOT NULL, \
                open numeric NOT NULL, \
                high numeric NOT NULL, \
                low numeric NOT NULL, \
                close numeric NOT NULL, \
                volume numeric NOT NULL, \
                trade_count bigint NOT NULL, \
                UNIQUE (ts_open, instrument_id, span, source) \
            )",
        )
        .execute(pool)
        .await;
        if let Err(sqlx::Error::Database(db_error)) = &result {
            if db_error.code().as_deref() == Some("23505") {
                return;
            }
        }
        result.unwrap();
    }

    async fn cleanup(pool: &PgPool, instrument_id: &str) {
        sqlx::query("DELETE FROM md_bars_1m WHERE instrument_id = $1")
            .bind(instrument_id)
            .execute(pool)
            .await
            .unwrap();
    }

    fn to_timestamptz(ts_ns: i64) -> DateTime<Utc> {
        let secs = ts_ns.div_euclid(1_000_000_000);
        let nsecs = ts_ns.rem_euclid(1_000_000_000) as u32;
        DateTime::<Utc>::from_timestamp(secs, nsecs).unwrap()
    }

    async fn seed_bar(
        pool: &PgPool,
        instrument_id: &str,
        span: &str,
        ts_open_ns: i64,
        price: &str,
    ) {
        let p: Decimal = price.parse().unwrap();
        sqlx::query(
            "INSERT INTO md_bars_1m (ts_open, instrument_id, span, source, ts_open_ns, open, high, low, close, volume, trade_count) \
             VALUES ($1, $2, $3, 0, $4, $5, $5, $5, $5, 0, 1) \
             ON CONFLICT (ts_open, instrument_id, span, source) DO NOTHING",
        )
        .bind(to_timestamptz(ts_open_ns))
        .bind(instrument_id)
        .bind(span)
        .bind(ts_open_ns)
        .bind(p)
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    #[ignore]
    async fn fetch_bars_returns_seeded_rows_in_ts_open_ns_order_with_decimal_ohlcv() {
        let pool = pool().await;
        let instrument_id = "BACKTESTER-TS-BARS-IT-ORDER.X";
        cleanup(&pool, instrument_id).await;
        seed_bar(&pool, instrument_id, "1m", 2_000, "11.0").await;
        seed_bar(&pool, instrument_id, "1m", 1_000, "10.0").await;
        seed_bar(&pool, instrument_id, "1m", 3_000, "12.0").await;

        let bars = fetch_bars(&pool, instrument_id, "1m", 0, 10_000)
            .await
            .unwrap();

        assert_eq!(bars.len(), 3);
        assert_eq!(bars[0].ts_ns, 1_000);
        assert_eq!(bars[1].ts_ns, 2_000);
        assert_eq!(bars[2].ts_ns, 3_000);
        assert_eq!(bars[0].close, "10.0".parse::<Decimal>().unwrap());
        assert_eq!(bars[1].close, "11.0".parse::<Decimal>().unwrap());
        assert_eq!(bars[2].close, "12.0".parse::<Decimal>().unwrap());

        cleanup(&pool, instrument_id).await;
    }

    #[tokio::test]
    #[ignore]
    async fn fetch_bars_returns_empty_for_an_unknown_instrument() {
        let pool = pool().await;

        let bars = fetch_bars(&pool, "BACKTESTER-TS-BARS-IT-UNKNOWN.X", "1m", 0, 10_000)
            .await
            .unwrap();

        assert!(bars.is_empty());
    }

    #[tokio::test]
    #[ignore]
    async fn fetch_bars_respects_the_span_filter() {
        let pool = pool().await;
        let instrument_id = "BACKTESTER-TS-BARS-IT-SPAN.X";
        cleanup(&pool, instrument_id).await;
        seed_bar(&pool, instrument_id, "1m", 1_000, "10.0").await;
        seed_bar(&pool, instrument_id, "5m", 1_000, "999.0").await;

        let bars = fetch_bars(&pool, instrument_id, "1m", 0, 10_000)
            .await
            .unwrap();

        assert_eq!(bars.len(), 1);
        assert_eq!(bars[0].close, "10.0".parse::<Decimal>().unwrap());

        cleanup(&pool, instrument_id).await;
    }
}
