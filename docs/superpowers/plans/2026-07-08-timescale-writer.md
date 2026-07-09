# Timescale Writer Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Persist all four `md.*` market-data topics into TimescaleDB hypertables from a durable, at-least-once sink task inside the `consolidator` service.

**Architecture:** A new `persist` module inside `services/consolidator`, spawned from `main.rs` beside the bar aggregator. Four independent bus-consumer loops (one per topic) micro-batch rows and flush them with `INSERT ... ON CONFLICT DO NOTHING`, committing Kafka offsets only after a successful DB write. Schema is created on startup via sqlx migrations. Pure row-mapping and pure connection-building are unit-tested; the DB and bus wiring are exercised by an env-gated integration test and the local E2E recipe.

**Tech Stack:** Rust (tokio, sqlx 0.8 + postgres/rust_decimal/chrono, rdkafka via `bus`), TimescaleDB 2.17 / pg16, `rust_decimal`, `chrono`, prost wire types from `crates/contracts`.

## Global Constraints

- **Money is never a float.** Prices/sizes/mids parse via `marketdata::decimal::parse_decimal` into `rust_decimal::Decimal` and bind to `NUMERIC`. Never `f64`.
- **No config constants in code.** Every knob is an env var with a dev-safe default (`common::config::env_or` / `env_parse`).
- **No secrets in code or manifests.** `PGPASSWORD` comes from the existing `trading-secrets` Secret (`POSTGRES_PASSWORD` key).
- **Errors:** `thiserror` in library crates, `anyhow` only at binary edges (`main.rs`).
- **Additive-only contracts.** This task adds NO proto change; `scripts/check_proto_additive.py` must remain a no-op.
- **Shared dependency versions live in `[workspace.dependencies]`** — reference with `{ workspace = true }`.
- **Lints gate:** `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --all --check` must pass.
- **Branch:** `phase-1-timescale-writer` (already created, stacked on `phase-1-synth`). Conventional-commit messages, one commit per task step group.

---

### Task 1: DB dependencies + connection builder

**Files:**
- Modify: `services/consolidator/Cargo.toml`
- Create: `services/consolidator/src/db.rs`
- Modify: `services/consolidator/src/main.rs` (add `mod db;`)

**Interfaces:**
- Produces:
  - `struct db::PgConfig { host: String, port: u16, user: String, password: String, database: String }`
  - `db::PgConfig::from_env() -> PgConfig`
  - `db::build_options(cfg: &PgConfig) -> sqlx::postgres::PgConnectOptions`
  - `async db::connect(cfg: &PgConfig) -> Result<sqlx::PgPool, sqlx::Error>`

- [ ] **Step 1: Add deps to `services/consolidator/Cargo.toml`**

Add under `[dependencies]` (leave existing lines intact):

```toml
sqlx = { workspace = true }
chrono = { workspace = true }
rust_decimal = { workspace = true }
```

- [ ] **Step 2: Write the failing test**

Create `services/consolidator/src/db.rs`:

```rust
//! Postgres/TimescaleDB connection wiring for the market-data sink. Connection
//! parts come from discrete env vars (no password baked into a URL string).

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
            database: common::config::env_or("PGDATABASE", "trading"),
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
        .max_connections(8)
        .connect_with(build_options(cfg))
        .await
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
}
```

- [ ] **Step 3: Wire the module into `main.rs`**

In `services/consolidator/src/main.rs`, add `mod db;` beside `mod aggregate;`.

- [ ] **Step 4: Run the test to verify it passes**

Run: `cargo test -p consolidator db::tests::build_options_maps_every_part`
Expected: PASS (1 passed). If `mod db;` is missing the crate won't compile — add it.

- [ ] **Step 5: Lint + commit**

```bash
cargo fmt --all
cargo clippy -p consolidator --all-targets -- -D warnings
git add services/consolidator/Cargo.toml services/consolidator/src/db.rs services/consolidator/src/main.rs
git commit -m "feat(consolidator): postgres connection config for the timescale sink"
```

---

### Task 2: Migration — hypertable schema

**Files:**
- Create: `services/consolidator/migrations/0001_market_hypertables.sql`
- Modify: `services/consolidator/src/db.rs` (add `run_migrations`)
- Create: `services/consolidator/tests/migrations_it.rs` (env-gated integration test)

**Interfaces:**
- Produces: `async db::run_migrations(pool: &sqlx::PgPool) -> Result<(), sqlx::migrate::MigrateError>`

- [ ] **Step 1: Write the migration SQL**

Create `services/consolidator/migrations/0001_market_hypertables.sql`:

```sql
-- Market-data hypertables. Money is NUMERIC (never float); the partition column
-- is a timestamptz derived from event-ns; raw *_ns kept as bigint for exactness;
-- source is the proto enum's smallint; seq is NUMERIC(20,0), lossless for uint64.
-- TimescaleDB requires any unique index to include the partition column.
CREATE EXTENSION IF NOT EXISTS timescaledb;

-- md.trades.v1 -> md_trades
CREATE TABLE md_trades (
    ts_event      timestamptz   NOT NULL,
    instrument_id text          NOT NULL,
    source        smallint      NOT NULL,
    ts_event_ns   bigint        NOT NULL,
    ts_recv_ns    bigint        NOT NULL,
    price         numeric       NOT NULL,
    size          numeric       NOT NULL,
    seq           numeric(20,0) NOT NULL,
    UNIQUE (ts_event, instrument_id, source, seq)
);
SELECT create_hypertable('md_trades', by_range('ts_event', INTERVAL '1 day'));
ALTER TABLE md_trades SET (timescaledb.compress, timescaledb.compress_segmentby = 'instrument_id');
SELECT add_compression_policy('md_trades', INTERVAL '7 days');

-- md.quotes.v1 -> md_quotes
CREATE TABLE md_quotes (
    ts_event      timestamptz   NOT NULL,
    instrument_id text          NOT NULL,
    source        smallint      NOT NULL,
    ts_event_ns   bigint        NOT NULL,
    ts_recv_ns    bigint        NOT NULL,
    bid_px        numeric       NOT NULL,
    bid_sz        numeric       NOT NULL,
    ask_px        numeric       NOT NULL,
    ask_sz        numeric       NOT NULL,
    seq           numeric(20,0) NOT NULL,
    UNIQUE (ts_event, instrument_id, source, seq)
);
SELECT create_hypertable('md_quotes', by_range('ts_event', INTERVAL '1 day'));
ALTER TABLE md_quotes SET (timescaledb.compress, timescaledb.compress_segmentby = 'instrument_id');
SELECT add_compression_policy('md_quotes', INTERVAL '7 days');

-- md.bars.1m.v1 -> md_bars_1m
CREATE TABLE md_bars_1m (
    ts_open       timestamptz   NOT NULL,
    instrument_id text          NOT NULL,
    span          text          NOT NULL,
    source        smallint      NOT NULL,
    ts_open_ns    bigint        NOT NULL,
    open          numeric       NOT NULL,
    high          numeric       NOT NULL,
    low           numeric       NOT NULL,
    close         numeric       NOT NULL,
    volume        numeric       NOT NULL,
    trade_count   bigint        NOT NULL,
    UNIQUE (ts_open, instrument_id, span, source)
);
SELECT create_hypertable('md_bars_1m', by_range('ts_open', INTERVAL '7 days'));
ALTER TABLE md_bars_1m SET (timescaledb.compress, timescaledb.compress_segmentby = 'instrument_id');
SELECT add_compression_policy('md_bars_1m', INTERVAL '7 days');

-- md.crypto_mid.v1 -> md_crypto_mid
CREATE TABLE md_crypto_mid (
    ts                  timestamptz NOT NULL,
    instrument_id       text        NOT NULL,
    ts_ns               bigint      NOT NULL,
    mid                 numeric     NOT NULL,
    venue_deviation_bps numeric     NOT NULL,
    venue_count         integer     NOT NULL,
    UNIQUE (ts, instrument_id)
);
SELECT create_hypertable('md_crypto_mid', by_range('ts', INTERVAL '7 days'));
ALTER TABLE md_crypto_mid SET (timescaledb.compress, timescaledb.compress_segmentby = 'instrument_id');
SELECT add_compression_policy('md_crypto_mid', INTERVAL '7 days');
```

- [ ] **Step 2: Add `run_migrations` to `db.rs`**

Append to `services/consolidator/src/db.rs` (above the `#[cfg(test)]` block):

```rust
/// Apply all embedded migrations (idempotent). Runs on service startup before
/// any consumer, so the tables exist before the first insert.
pub async fn run_migrations(pool: &PgPool) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!("./migrations").run(pool).await
}
```

- [ ] **Step 3: Write the env-gated integration test**

Create `services/consolidator/tests/migrations_it.rs`:

```rust
//! Integration test: runs the real migrations against a throwaway TimescaleDB.
//! Ignored by default so plain `cargo test` needs no database. Run it with a
//! container up and TIMESCALE_TEST_URL pointing at it (see the plan's E2E task).

#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn migrations_create_four_hypertables() {
    let url = std::env::var("TIMESCALE_TEST_URL").expect("TIMESCALE_TEST_URL");
    let pool = sqlx::PgPool::connect(&url).await.expect("connect");
    consolidator::db::run_migrations(&pool).await.expect("migrate");

    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM timescaledb_information.hypertables \
         WHERE hypertable_name IN ('md_trades','md_quotes','md_bars_1m','md_crypto_mid')",
    )
    .fetch_one(&pool)
    .await
    .expect("query hypertables");

    assert_eq!(count, 4);
}
```

Note: an integration test in `tests/` references the crate by name, so the
crate must expose `db`. Confirm `services/consolidator/src/main.rs` (or a
`lib.rs`) makes `db` reachable — see Step 4.

- [ ] **Step 4: Make `db` reachable from the integration test**

`consolidator` is a binary crate; `tests/` can only see a library target. Create `services/consolidator/src/lib.rs`:

```rust
//! Library surface for the consolidator, so integration tests in `tests/` can
//! reach internal modules. The binary (`main.rs`) uses these same modules.
pub mod db;
```

Add a `[lib]`/`[[bin]]` split to `services/consolidator/Cargo.toml` so both targets build from `src/`:

```toml
[lib]
name = "consolidator"
path = "src/lib.rs"

[[bin]]
name = "consolidator"
path = "src/main.rs"
```

In `src/main.rs`, replace `mod db;` with `use consolidator::db;` (the module now lives in the library). Keep `mod aggregate;` as-is (binary-only).

- [ ] **Step 5: Verify unit tests still pass and the crate builds**

Run: `cargo test -p consolidator`
Expected: PASS; the `migrations_create_four_hypertables` test shows as `ignored`.

- [ ] **Step 6: Run the migration against a real container (manual verification)**

```bash
docker run -d --name capy-ts -p 5433:5432 \
  -e POSTGRES_USER=trading -e POSTGRES_PASSWORD=trading -e POSTGRES_DB=trading \
  timescale/timescaledb:2.17.2-pg16
# wait ~5s for boot, then:
TIMESCALE_TEST_URL=postgres://trading:trading@localhost:5433/trading \
  cargo test -p consolidator --test migrations_it -- --ignored --nocapture
```
Expected: PASS (1 passed). Tear down: `docker rm -f capy-ts`.

- [ ] **Step 7: Lint + commit**

```bash
cargo fmt --all
cargo clippy -p consolidator --all-targets -- -D warnings
git add services/consolidator/Cargo.toml services/consolidator/src/db.rs \
  services/consolidator/src/lib.rs services/consolidator/src/main.rs \
  services/consolidator/migrations/0001_market_hypertables.sql \
  services/consolidator/tests/migrations_it.rs
git commit -m "feat(consolidator): timescale hypertable migrations + startup runner"
```

---

### Task 3: Row-mapping (pure, unit-tested)

**Files:**
- Create: `services/consolidator/src/rows.rs`
- Modify: `services/consolidator/src/lib.rs` (add `pub mod rows;`)

**Interfaces:**
- Consumes: `contracts::proto::market::{Trade, Quote, Bar, CryptoMid}`, `marketdata::decimal::parse_decimal`.
- Produces:
  - `struct rows::TradeRow { ts_event, instrument_id, source: i16, ts_event_ns, ts_recv_ns, price: Decimal, size: Decimal, seq: Decimal }`
  - `struct rows::QuoteRow { ts_event, instrument_id, source: i16, ts_event_ns, ts_recv_ns, bid_px, bid_sz, ask_px, ask_sz: Decimal, seq: Decimal }`
  - `struct rows::BarRow { ts_open, instrument_id, span: String, source: i16, ts_open_ns, open, high, low, close, volume: Decimal, trade_count: i64 }`
  - `struct rows::CryptoMidRow { ts, instrument_id, ts_ns, mid: Decimal, venue_deviation_bps: Decimal, venue_count: i32 }`
  - `rows::trade_row(&Trade) -> Result<TradeRow, MoneyError>` and the three siblings `quote_row`, `bar_row`, `crypto_mid_row`.

- [ ] **Step 1: Write the failing tests + row module**

Create `services/consolidator/src/rows.rs`:

```rust
//! Pure mapping from bus wire types to typed DB rows. Money parses through
//! `rust_decimal` (never f64); event-ns becomes a UTC timestamptz; uint64 `seq`
//! becomes a lossless NUMERIC via `Decimal`.

use chrono::{DateTime, Utc};
use contracts::proto::market::{Bar, CryptoMid, Quote, Trade};
use marketdata::decimal::{parse_decimal, MoneyError};
use rust_decimal::Decimal;

fn ns_to_ts(ns: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_nanos(ns)
}

pub struct TradeRow {
    pub ts_event: DateTime<Utc>,
    pub instrument_id: String,
    pub source: i16,
    pub ts_event_ns: i64,
    pub ts_recv_ns: i64,
    pub price: Decimal,
    pub size: Decimal,
    pub seq: Decimal,
}

pub fn trade_row(t: &Trade) -> Result<TradeRow, MoneyError> {
    Ok(TradeRow {
        ts_event: ns_to_ts(t.ts_event_ns),
        instrument_id: t.instrument_id.clone(),
        source: t.source as i16,
        ts_event_ns: t.ts_event_ns,
        ts_recv_ns: t.ts_recv_ns,
        price: parse_decimal(&t.price)?,
        size: parse_decimal(&t.size)?,
        seq: Decimal::from(t.seq),
    })
}

pub struct QuoteRow {
    pub ts_event: DateTime<Utc>,
    pub instrument_id: String,
    pub source: i16,
    pub ts_event_ns: i64,
    pub ts_recv_ns: i64,
    pub bid_px: Decimal,
    pub bid_sz: Decimal,
    pub ask_px: Decimal,
    pub ask_sz: Decimal,
    pub seq: Decimal,
}

pub fn quote_row(q: &Quote) -> Result<QuoteRow, MoneyError> {
    Ok(QuoteRow {
        ts_event: ns_to_ts(q.ts_event_ns),
        instrument_id: q.instrument_id.clone(),
        source: q.source as i16,
        ts_event_ns: q.ts_event_ns,
        ts_recv_ns: q.ts_recv_ns,
        bid_px: parse_decimal(&q.bid_px)?,
        bid_sz: parse_decimal(&q.bid_sz)?,
        ask_px: parse_decimal(&q.ask_px)?,
        ask_sz: parse_decimal(&q.ask_sz)?,
        seq: Decimal::from(q.seq),
    })
}

pub struct BarRow {
    pub ts_open: DateTime<Utc>,
    pub instrument_id: String,
    pub span: String,
    pub source: i16,
    pub ts_open_ns: i64,
    pub open: Decimal,
    pub high: Decimal,
    pub low: Decimal,
    pub close: Decimal,
    pub volume: Decimal,
    pub trade_count: i64,
}

pub fn bar_row(b: &Bar) -> Result<BarRow, MoneyError> {
    Ok(BarRow {
        ts_open: ns_to_ts(b.ts_open_ns),
        instrument_id: b.instrument_id.clone(),
        span: b.span.clone(),
        source: b.source as i16,
        ts_open_ns: b.ts_open_ns,
        open: parse_decimal(&b.open)?,
        high: parse_decimal(&b.high)?,
        low: parse_decimal(&b.low)?,
        close: parse_decimal(&b.close)?,
        volume: parse_decimal(&b.volume)?,
        trade_count: b.trade_count as i64,
    })
}

pub struct CryptoMidRow {
    pub ts: DateTime<Utc>,
    pub instrument_id: String,
    pub ts_ns: i64,
    pub mid: Decimal,
    pub venue_deviation_bps: Decimal,
    pub venue_count: i32,
}

pub fn crypto_mid_row(c: &CryptoMid) -> Result<CryptoMidRow, MoneyError> {
    Ok(CryptoMidRow {
        ts: ns_to_ts(c.ts_ns),
        instrument_id: c.instrument_id.clone(),
        ts_ns: c.ts_ns,
        mid: parse_decimal(&c.mid)?,
        venue_deviation_bps: parse_decimal(&c.venue_deviation_bps)?,
        venue_count: c.venue_count as i32,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::proto::market::Source;

    fn sample_trade() -> Trade {
        Trade {
            instrument_id: "AAPL.US".to_string(),
            source: Source::Synth as i32,
            ts_event_ns: 1_700_000_000_000_000_000,
            ts_recv_ns: 1_700_000_000_000_000_100,
            price: "100.25".to_string(),
            size: "10".to_string(),
            seq: u64::MAX,
        }
    }

    #[test]
    fn trade_ns_becomes_utc_timestamp() {
        let r = trade_row(&sample_trade()).unwrap();
        assert_eq!(r.ts_event.timestamp_nanos_opt(), Some(1_700_000_000_000_000_000));
    }

    #[test]
    fn trade_price_preserves_decimal_exactly() {
        let r = trade_row(&sample_trade()).unwrap();
        assert_eq!(r.price.to_string(), "100.25");
    }

    #[test]
    fn trade_source_maps_to_enum_smallint() {
        let r = trade_row(&sample_trade()).unwrap();
        assert_eq!(r.source, 7); // Source::Synth
    }

    #[test]
    fn trade_seq_is_lossless_for_max_u64() {
        let r = trade_row(&sample_trade()).unwrap();
        assert_eq!(r.seq.to_string(), u64::MAX.to_string());
    }

    #[test]
    fn bad_money_is_rejected_not_coerced() {
        let mut t = sample_trade();
        t.price = "not-a-number".to_string();
        assert!(trade_row(&t).is_err());
    }

    #[test]
    fn bar_maps_ohlcv_and_trade_count() {
        let b = Bar {
            instrument_id: "AAPL.US".to_string(),
            span: "1m".to_string(),
            ts_open_ns: 1_700_000_000_000_000_000,
            open: "99.99".to_string(),
            high: "100.25".to_string(),
            low: "99.97".to_string(),
            close: "100.25".to_string(),
            volume: "4183".to_string(),
            trade_count: 88,
            source: Source::Synth as i32,
        };
        let r = bar_row(&b).unwrap();
        assert_eq!(r.span, "1m");
        assert_eq!(r.close.to_string(), "100.25");
        assert_eq!(r.trade_count, 88);
    }
}
```

- [ ] **Step 2: Expose the module**

In `services/consolidator/src/lib.rs`, add `pub mod rows;`.

- [ ] **Step 3: Run tests to verify they pass**

Run: `cargo test -p consolidator rows::`
Expected: PASS (6 passed).

- [ ] **Step 4: Lint + commit**

```bash
cargo fmt --all
cargo clippy -p consolidator --all-targets -- -D warnings
git add services/consolidator/src/rows.rs services/consolidator/src/lib.rs
git commit -m "feat(consolidator): pure wire-type -> DB row mapping with tests"
```

---

### Task 4: Batch inserts (ON CONFLICT DO NOTHING)

**Files:**
- Create: `services/consolidator/src/insert.rs`
- Modify: `services/consolidator/src/lib.rs` (add `pub mod insert;`)
- Modify: `services/consolidator/tests/migrations_it.rs` (add an idempotency test)

**Interfaces:**
- Consumes: `rows::{TradeRow, QuoteRow, BarRow, CryptoMidRow}`, `sqlx::PgPool`.
- Produces:
  - `async insert::insert_trades(pool: &PgPool, rows: &[TradeRow]) -> Result<u64, sqlx::Error>`
  - `async insert::insert_quotes(pool, &[QuoteRow]) -> Result<u64, sqlx::Error>`
  - `async insert::insert_bars(pool, &[BarRow]) -> Result<u64, sqlx::Error>`
  - `async insert::insert_crypto_mid(pool, &[CryptoMidRow]) -> Result<u64, sqlx::Error>`
  - Each returns rows actually inserted (`rows_affected`, so a full-conflict batch returns 0).

- [ ] **Step 1: Write the insert module**

Create `services/consolidator/src/insert.rs`:

```rust
//! Batched, idempotent inserts. Each flush is one multi-row INSERT with
//! ON CONFLICT DO NOTHING, so replayed/at-least-once duplicates are absorbed.

use sqlx::{PgPool, Postgres, QueryBuilder};

use crate::rows::{BarRow, CryptoMidRow, QuoteRow, TradeRow};

pub async fn insert_trades(pool: &PgPool, rows: &[TradeRow]) -> Result<u64, sqlx::Error> {
    if rows.is_empty() {
        return Ok(0);
    }
    let mut qb: QueryBuilder<Postgres> = QueryBuilder::new(
        "INSERT INTO md_trades \
         (ts_event, instrument_id, source, ts_event_ns, ts_recv_ns, price, size, seq) ",
    );
    qb.push_values(rows, |mut b, r| {
        b.push_bind(r.ts_event)
            .push_bind(&r.instrument_id)
            .push_bind(r.source)
            .push_bind(r.ts_event_ns)
            .push_bind(r.ts_recv_ns)
            .push_bind(r.price)
            .push_bind(r.size)
            .push_bind(r.seq);
    });
    qb.push(" ON CONFLICT DO NOTHING");
    Ok(qb.build().execute(pool).await?.rows_affected())
}

pub async fn insert_quotes(pool: &PgPool, rows: &[QuoteRow]) -> Result<u64, sqlx::Error> {
    if rows.is_empty() {
        return Ok(0);
    }
    let mut qb: QueryBuilder<Postgres> = QueryBuilder::new(
        "INSERT INTO md_quotes \
         (ts_event, instrument_id, source, ts_event_ns, ts_recv_ns, bid_px, bid_sz, ask_px, ask_sz, seq) ",
    );
    qb.push_values(rows, |mut b, r| {
        b.push_bind(r.ts_event)
            .push_bind(&r.instrument_id)
            .push_bind(r.source)
            .push_bind(r.ts_event_ns)
            .push_bind(r.ts_recv_ns)
            .push_bind(r.bid_px)
            .push_bind(r.bid_sz)
            .push_bind(r.ask_px)
            .push_bind(r.ask_sz)
            .push_bind(r.seq);
    });
    qb.push(" ON CONFLICT DO NOTHING");
    Ok(qb.build().execute(pool).await?.rows_affected())
}

pub async fn insert_bars(pool: &PgPool, rows: &[BarRow]) -> Result<u64, sqlx::Error> {
    if rows.is_empty() {
        return Ok(0);
    }
    let mut qb: QueryBuilder<Postgres> = QueryBuilder::new(
        "INSERT INTO md_bars_1m \
         (ts_open, instrument_id, span, source, ts_open_ns, open, high, low, close, volume, trade_count) ",
    );
    qb.push_values(rows, |mut b, r| {
        b.push_bind(r.ts_open)
            .push_bind(&r.instrument_id)
            .push_bind(&r.span)
            .push_bind(r.source)
            .push_bind(r.ts_open_ns)
            .push_bind(r.open)
            .push_bind(r.high)
            .push_bind(r.low)
            .push_bind(r.close)
            .push_bind(r.volume)
            .push_bind(r.trade_count);
    });
    qb.push(" ON CONFLICT DO NOTHING");
    Ok(qb.build().execute(pool).await?.rows_affected())
}

pub async fn insert_crypto_mid(pool: &PgPool, rows: &[CryptoMidRow]) -> Result<u64, sqlx::Error> {
    if rows.is_empty() {
        return Ok(0);
    }
    let mut qb: QueryBuilder<Postgres> = QueryBuilder::new(
        "INSERT INTO md_crypto_mid \
         (ts, instrument_id, ts_ns, mid, venue_deviation_bps, venue_count) ",
    );
    qb.push_values(rows, |mut b, r| {
        b.push_bind(r.ts)
            .push_bind(&r.instrument_id)
            .push_bind(r.ts_ns)
            .push_bind(r.mid)
            .push_bind(r.venue_deviation_bps)
            .push_bind(r.venue_count);
    });
    qb.push(" ON CONFLICT DO NOTHING");
    Ok(qb.build().execute(pool).await?.rows_affected())
}
```

- [ ] **Step 2: Expose the module**

In `services/consolidator/src/lib.rs`, add `pub mod insert;`.

- [ ] **Step 3: Add the idempotency integration test**

Append to `services/consolidator/tests/migrations_it.rs`:

```rust
#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn insert_trades_is_idempotent() {
    use chrono::DateTime;
    use consolidator::insert::insert_trades;
    use consolidator::rows::TradeRow;
    use rust_decimal::Decimal;

    let url = std::env::var("TIMESCALE_TEST_URL").expect("TIMESCALE_TEST_URL");
    let pool = sqlx::PgPool::connect(&url).await.expect("connect");
    consolidator::db::run_migrations(&pool).await.expect("migrate");

    // Isolate this test's rows so reruns are clean.
    sqlx::query("DELETE FROM md_trades WHERE instrument_id = 'IT.TEST'")
        .execute(&pool)
        .await
        .expect("cleanup");

    let row = TradeRow {
        ts_event: DateTime::from_timestamp_nanos(1_700_000_000_000_000_000),
        instrument_id: "IT.TEST".to_string(),
        source: 7,
        ts_event_ns: 1_700_000_000_000_000_000,
        ts_recv_ns: 1_700_000_000_000_000_050,
        price: Decimal::new(10025, 2), // 100.25
        size: Decimal::from(10u64),
        seq: Decimal::from(42u64),
    };

    let first = insert_trades(&pool, std::slice::from_ref(&row)).await.unwrap();
    let second = insert_trades(&pool, std::slice::from_ref(&row)).await.unwrap();

    assert_eq!(first, 1, "first insert writes the row");
    assert_eq!(second, 0, "duplicate is swallowed by ON CONFLICT DO NOTHING");
}
```

- [ ] **Step 4: Verify the crate builds and unit tests pass**

Run: `cargo test -p consolidator`
Expected: PASS; both integration tests show as `ignored`.

- [ ] **Step 5: Run the idempotency test against a container (manual verification)**

```bash
docker run -d --name capy-ts -p 5433:5432 \
  -e POSTGRES_USER=trading -e POSTGRES_PASSWORD=trading -e POSTGRES_DB=trading \
  timescale/timescaledb:2.17.2-pg16
# wait ~5s, then:
TIMESCALE_TEST_URL=postgres://trading:trading@localhost:5433/trading \
  cargo test -p consolidator --test migrations_it -- --ignored --nocapture
docker rm -f capy-ts
```
Expected: PASS (2 passed) — hypertables exist and duplicate insert is swallowed.

- [ ] **Step 6: Lint + commit**

```bash
cargo fmt --all
cargo clippy -p consolidator --all-targets -- -D warnings
git add services/consolidator/src/insert.rs services/consolidator/src/lib.rs \
  services/consolidator/tests/migrations_it.rs
git commit -m "feat(consolidator): batched idempotent hypertable inserts"
```

---

### Task 5: Manual-commit support on `bus::Consumer`

**Files:**
- Modify: `crates/bus/src/consumer.rs`

**Interfaces:**
- Produces:
  - `Consumer::<M>::subscribe_manual(brokers: &str, group: &str) -> Result<Self, BusError>` — same as `subscribe` but `enable.auto.commit = false`.
  - `Consumer::<M>::commit(&self) -> Result<(), BusError>` — commits the current consumer position.

- [ ] **Step 1: Add the constructor and commit method**

In `crates/bus/src/consumer.rs`, update the rdkafka imports and add two methods to the `impl<M: BusMessage> Consumer<M>` block. Change the import line:

```rust
use rdkafka::consumer::{CommitMode, Consumer as _, StreamConsumer};
```

Add inside the impl block (after `subscribe`):

```rust
    /// Like [`subscribe`](Self::subscribe) but with auto-commit **off**. The
    /// caller commits offsets explicitly via [`commit`](Self::commit) only after
    /// durably handling a batch, giving at-least-once delivery to a sink.
    pub fn subscribe_manual(brokers: &str, group: &str) -> Result<Self, BusError> {
        let inner: StreamConsumer = ClientConfig::new()
            .set("bootstrap.servers", brokers)
            .set("group.id", group)
            .set("enable.auto.commit", "false")
            .set("auto.offset.reset", "earliest")
            .create()?;
        inner.subscribe(&[M::TOPIC])?;
        Ok(Self {
            inner,
            _marker: PhantomData,
        })
    }

    /// Commit the current consumer position (offsets of everything received so
    /// far). Call only after the corresponding records are durably persisted.
    pub fn commit(&self) -> Result<(), BusError> {
        self.inner.commit_consumer_state(CommitMode::Async)?;
        Ok(())
    }
```

- [ ] **Step 2: Verify bus builds and existing tests pass**

Run: `cargo test -p bus`
Expected: PASS (existing topic/message tests unchanged).

Note: `subscribe_manual`/`commit` require a live broker to exercise behaviorally; they are covered by Task 7's E2E run. This step confirms they compile and don't regress `bus`.

- [ ] **Step 3: Lint + commit**

```bash
cargo fmt --all
cargo clippy -p bus --all-targets -- -D warnings
git add crates/bus/src/consumer.rs
git commit -m "feat(bus): manual-commit consumer for at-least-once sinks"
```

---

### Task 6: Persist loops + service wiring

**Files:**
- Create: `services/consolidator/src/persist.rs`
- Modify: `services/consolidator/src/lib.rs` (add `pub mod persist;`)
- Modify: `services/consolidator/src/main.rs` (spawn the writer)

**Interfaces:**
- Consumes: `bus::{Consumer, BusMessage}`, `db::PgPool`, `rows::*`, `insert::*`, `contracts::proto::market::{Trade, Quote, Bar, CryptoMid}`.
- Produces:
  - `struct persist::BatchConfig { max_rows: usize, flush_interval: Duration }` (derives `Clone, Copy`), `BatchConfig::from_env()`.
  - `persist::spawn_all(brokers: &str, pool: PgPool, cfg: BatchConfig)` — spawns one loop per topic.

- [ ] **Step 1: Write the persist module**

Create `services/consolidator/src/persist.rs`:

```rust
//! Durable market-data sink loops. One loop per topic, each on its own consumer
//! group, micro-batching rows and committing Kafka offsets only after a
//! successful flush (at-least-once; duplicates absorbed by ON CONFLICT).

use std::time::Duration;

use bus::{BusMessage, Consumer};
use contracts::proto::market::{Bar, CryptoMid, Quote, Trade};
use marketdata::decimal::MoneyError;
use sqlx::PgPool;
use tokio::time::{interval, MissedTickBehavior};
use tracing::warn;

use crate::insert;
use crate::rows;

/// Backoff after a consume error so a broker blip doesn't hot-loop.
const CONSUME_RETRY: Duration = Duration::from_secs(1);
/// Backoff before retrying a failed DB flush (the batch is retried, never dropped).
const DB_RETRY: Duration = Duration::from_secs(1);

/// Micro-batch sizing: flush at `max_rows` buffered or every `flush_interval`.
#[derive(Clone, Copy)]
pub struct BatchConfig {
    pub max_rows: usize,
    pub flush_interval: Duration,
}

impl BatchConfig {
    pub fn from_env() -> Self {
        Self {
            max_rows: common::config::env_parse("TIMESCALE_BATCH_MAX_ROWS", 500),
            flush_interval: Duration::from_millis(common::config::env_parse(
                "TIMESCALE_FLUSH_INTERVAL_MS",
                1000,
            )),
        }
    }
}

/// Ties a bus message type to its table, consumer group, row type, mapping, and
/// insert. Crate-private so `async fn` in the trait raises no exported-API lint.
pub(crate) trait Persistable: BusMessage {
    type Row;
    const TABLE: &'static str;
    const GROUP: &'static str;

    fn to_row(&self) -> Result<Self::Row, MoneyError>;
    async fn insert(pool: &PgPool, rows: &[Self::Row]) -> Result<u64, sqlx::Error>;
}

impl Persistable for Trade {
    type Row = rows::TradeRow;
    const TABLE: &'static str = "md_trades";
    const GROUP: &'static str = "timescale-writer-trades";
    fn to_row(&self) -> Result<Self::Row, MoneyError> {
        rows::trade_row(self)
    }
    async fn insert(pool: &PgPool, r: &[Self::Row]) -> Result<u64, sqlx::Error> {
        insert::insert_trades(pool, r).await
    }
}

impl Persistable for Quote {
    type Row = rows::QuoteRow;
    const TABLE: &'static str = "md_quotes";
    const GROUP: &'static str = "timescale-writer-quotes";
    fn to_row(&self) -> Result<Self::Row, MoneyError> {
        rows::quote_row(self)
    }
    async fn insert(pool: &PgPool, r: &[Self::Row]) -> Result<u64, sqlx::Error> {
        insert::insert_quotes(pool, r).await
    }
}

impl Persistable for Bar {
    type Row = rows::BarRow;
    const TABLE: &'static str = "md_bars_1m";
    const GROUP: &'static str = "timescale-writer-bars";
    fn to_row(&self) -> Result<Self::Row, MoneyError> {
        rows::bar_row(self)
    }
    async fn insert(pool: &PgPool, r: &[Self::Row]) -> Result<u64, sqlx::Error> {
        insert::insert_bars(pool, r).await
    }
}

impl Persistable for CryptoMid {
    type Row = rows::CryptoMidRow;
    const TABLE: &'static str = "md_crypto_mid";
    const GROUP: &'static str = "timescale-writer-crypto-mid";
    fn to_row(&self) -> Result<Self::Row, MoneyError> {
        rows::crypto_mid_row(self)
    }
    async fn insert(pool: &PgPool, r: &[Self::Row]) -> Result<u64, sqlx::Error> {
        insert::insert_crypto_mid(pool, r).await
    }
}

/// Describe the sink metrics once at startup.
fn describe_metrics() {
    metrics::describe_counter!("timescale_rows_written_total", "rows inserted into a hypertable");
    metrics::describe_counter!("timescale_insert_errors_total", "row-map or insert failures");
    metrics::describe_counter!("timescale_batch_flush_total", "hypertable batch flushes");
    metrics::describe_counter!("timescale_consume_errors_total", "bus consume failures in the sink");
}

/// Flush the buffer with unbounded retry (never drop, never advance the offset
/// past unwritten rows), then commit offsets.
async fn flush<P: Persistable>(pool: &PgPool, consumer: &Consumer<P>, buf: &mut Vec<P::Row>) {
    loop {
        match P::insert(pool, buf).await {
            Ok(written) => {
                metrics::counter!("timescale_rows_written_total", "table" => P::TABLE)
                    .increment(written);
                metrics::counter!("timescale_batch_flush_total", "table" => P::TABLE).increment(1);
                if let Err(err) = consumer.commit() {
                    warn!(table = P::TABLE, error = %err, "offset commit failed");
                }
                buf.clear();
                return;
            }
            Err(err) => {
                warn!(table = P::TABLE, error = %err, "insert failed; retrying batch");
                metrics::counter!("timescale_insert_errors_total", "table" => P::TABLE).increment(1);
                tokio::time::sleep(DB_RETRY).await;
            }
        }
    }
}

/// Run one topic's sink loop forever.
async fn run_loop<P: Persistable>(
    brokers: String,
    pool: PgPool,
    cfg: BatchConfig,
) -> anyhow::Result<()> {
    let consumer: Consumer<P> = Consumer::subscribe_manual(&brokers, P::GROUP)?;
    let mut buf: Vec<P::Row> = Vec::with_capacity(cfg.max_rows);
    let mut tick = interval(cfg.flush_interval);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            received = consumer.recv() => match received {
                Ok(msg) => match msg.to_row() {
                    Ok(row) => {
                        buf.push(row);
                        if buf.len() >= cfg.max_rows {
                            flush::<P>(&pool, &consumer, &mut buf).await;
                        }
                    }
                    Err(err) => {
                        warn!(table = P::TABLE, error = %err, "row map failed; skipping");
                        metrics::counter!("timescale_insert_errors_total", "table" => P::TABLE)
                            .increment(1);
                    }
                },
                Err(err) => {
                    warn!(table = P::TABLE, error = %err, "consume failed");
                    metrics::counter!("timescale_consume_errors_total", "table" => P::TABLE)
                        .increment(1);
                    tokio::time::sleep(CONSUME_RETRY).await;
                }
            },
            _ = tick.tick() => {
                if !buf.is_empty() {
                    flush::<P>(&pool, &consumer, &mut buf).await;
                }
            }
        }
    }
}

fn spawn_one<P: Persistable + 'static>(brokers: &str, pool: PgPool, cfg: BatchConfig) {
    let brokers = brokers.to_string();
    tokio::spawn(async move {
        if let Err(err) = run_loop::<P>(brokers, pool, cfg).await {
            tracing::error!(table = P::TABLE, error = %err, "persist loop exited");
        }
    });
}

/// Spawn a persist loop per market-data topic.
pub fn spawn_all(brokers: &str, pool: PgPool, cfg: BatchConfig) {
    describe_metrics();
    spawn_one::<Trade>(brokers, pool.clone(), cfg);
    spawn_one::<Quote>(brokers, pool.clone(), cfg);
    spawn_one::<Bar>(brokers, pool.clone(), cfg);
    spawn_one::<CryptoMid>(brokers, pool, cfg);
}
```

- [ ] **Step 2: Expose the module**

In `services/consolidator/src/lib.rs`, add `pub mod persist;`.

- [ ] **Step 3: Wire the writer into `main.rs`**

Replace the body of `services/consolidator/src/main.rs` with:

```rust
//! Market-data consolidation: derive reference series from the raw bus AND
//! durably sink market data into TimescaleDB. Phase 1 ships the bar aggregator
//! (`md.trades.v1` -> 1m bars -> `md.bars.1m.v1`, see `aggregate.rs`) and the
//! Timescale writer (all `md.*` topics -> hypertables, see `persist.rs`); the
//! crypto consolidator lands later in phase 1.
//!
//! Alongside its consumers it runs the shared service runtime (JSON tracing,
//! Prometheus `/metrics`, SNTP clock-drift in `/healthz` + `/readyz`).

mod aggregate;

use consolidator::{db, persist};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();
    let brokers = common::config::env_or("KAFKA_BROKERS", "localhost:9092");

    // Bar aggregator (existing).
    {
        let brokers = brokers.clone();
        tokio::spawn(async move {
            if let Err(err) = aggregate::run(brokers).await {
                tracing::error!(error = %err, "bar aggregation task exited");
            }
        });
    }

    // Timescale writer. If Postgres is unreachable at boot the service still
    // serves health (writer disabled), mirroring feed-handlers without creds.
    let pg = db::PgConfig::from_env();
    match db::connect(&pg).await {
        Ok(pool) => match db::run_migrations(&pool).await {
            Ok(()) => persist::spawn_all(&brokers, pool, persist::BatchConfig::from_env()),
            Err(err) => tracing::error!(error = %err, "migrations failed; timescale writer disabled"),
        },
        Err(err) => tracing::error!(error = %err, "postgres connect failed; timescale writer disabled"),
    }

    common::run("consolidator").await
}
```

- [ ] **Step 4: Verify the whole crate builds and unit tests pass**

Run: `cargo test -p consolidator`
Expected: PASS (db + rows unit tests; integration tests `ignored`).

Note: the loop/commit behavior is verified end-to-end in Task 7 (needs a live broker + DB). This step confirms compilation and no unit-test regressions.

- [ ] **Step 5: Lint + commit**

```bash
cargo fmt --all
cargo clippy -p consolidator --all-targets -- -D warnings
git add services/consolidator/src/persist.rs services/consolidator/src/lib.rs \
  services/consolidator/src/main.rs
git commit -m "feat(consolidator): durable timescale sink loops wired into the service"
```

---

### Task 7: E2E verification (synth → bus → hypertables)

**Files:**
- No source changes. Optional: update the `local-e2e-redpanda-recipe` memory to add the TimescaleDB container.

**Interfaces:** none (verification only).

- [ ] **Step 1: Bring up Redpanda + TimescaleDB and create topics**

```bash
docker run -d --name capy-redpanda -p 9092:9092 \
  docker.redpanda.com/redpandadata/redpanda:v24.2.7 redpanda start \
  --overprovisioned --smp 1 --memory 1G --reserve-memory 0M --node-id 0 --check=false \
  --kafka-addr PLAINTEXT://0.0.0.0:9092 --advertise-kafka-addr PLAINTEXT://localhost:9092
docker run -d --name capy-ts -p 5432:5432 \
  -e POSTGRES_USER=trading -e POSTGRES_PASSWORD=trading -e POSTGRES_DB=trading \
  timescale/timescaledb:2.17.2-pg16
docker exec capy-redpanda rpk topic create md.trades.v1 md.bars.1m.v1 -p 1
```

- [ ] **Step 2: Build binaries**

Run: `cargo build -p consolidator -p synth`
Expected: builds clean.

- [ ] **Step 3: Run synth + consolidator against the local stack**

```bash
KAFKA_BROKERS=localhost:9092 ./target/debug/synth &
KAFKA_BROKERS=localhost:9092 PGHOST=localhost PGPASSWORD=trading \
  BIND_ADDR=127.0.0.1:18080 ./target/debug/consolidator &
```

Let it run **>70 seconds** (bars only flush after a full minute boundary; trades flush within `TIMESCALE_FLUSH_INTERVAL_MS`).

- [ ] **Step 4: Verify rows landed in both hypertables**

```bash
docker exec capy-ts psql -U trading -d trading -c \
  "SELECT count(*) AS trades FROM md_trades;"
docker exec capy-ts psql -U trading -d trading -c \
  "SELECT count(*) AS bars, min(ts_open), max(ts_open) FROM md_bars_1m;"
docker exec capy-ts psql -U trading -d trading -c \
  "SELECT instrument_id, open, high, low, close, volume, trade_count \
   FROM md_bars_1m ORDER BY ts_open DESC LIMIT 3;"
```
Expected: `md_trades` count grows steadily; `md_bars_1m` has ≥1 row after a minute; OHLCV are exact decimals matching the synth walk. Also check `consolidator_bars_produced_total` and `timescale_rows_written_total` on `http://127.0.0.1:18080/metrics`.

- [ ] **Step 5: Verify idempotency across a restart (at-least-once)**

Stop and restart the consolidator, let it run ~10s, and confirm `md_trades` has no duplicated `(ts_event, instrument_id, source, seq)` rows:

```bash
docker exec capy-ts psql -U trading -d trading -c \
  "SELECT count(*) - count(DISTINCT (ts_event, instrument_id, source, seq)) AS dupes FROM md_trades;"
```
Expected: `dupes = 0`.

- [ ] **Step 6: Tear down**

```bash
pkill -x synth; pkill -x consolidator
docker rm -f capy-redpanda capy-ts
```

- [ ] **Step 7: Commit any recipe/memory doc updates (if made)**

```bash
git add -- <explicit paths only>   # never `git add -A` (tracked .env.example holds real secrets)
git commit -m "docs: E2E recipe for the timescale writer"
```

---

### Task 8: Manifests — Postgres env for consolidator

**Files:**
- Modify: `deploy/k8s/base/services.yaml` (consolidator container)

**Interfaces:** none.

- [ ] **Step 1: Add PG env to the consolidator container**

In `deploy/k8s/base/services.yaml`, in the `consolidator` container spec, add an `env:` block right after the existing `envFrom:` block (before `livenessProbe:`):

```yaml
          env:
            - { name: PGHOST, value: postgres }
            - { name: PGUSER, value: trading }
            - { name: PGDATABASE, value: trading }
            - name: PGPASSWORD
              valueFrom:
                secretKeyRef: { name: trading-secrets, key: POSTGRES_PASSWORD }
```

(`PGPORT` defaults to 5432 in code; `PGHOST=postgres` targets the in-cluster Service from `infra.yaml`.)

- [ ] **Step 2: Verify all overlays still build**

```bash
for ov in local ci devbox prod; do
  echo "== $ov =="; kustomize build deploy/k8s/overlays/$ov >/dev/null && echo OK
done
```
Expected: `OK` for all four.

- [ ] **Step 3: Commit**

```bash
git add deploy/k8s/base/services.yaml
git commit -m "chore(deploy): postgres env for the consolidator timescale writer"
```

---

### Task 9: Full verification gate + PLAN.md

**Files:**
- Modify: `PLAN.md` (check off the Timescale writer task)

- [ ] **Step 1: Run the whole gate**

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
python3 scripts/check_proto_additive.py
python3 scripts/validate_contracts.py
```
Expected: fmt clean; clippy zero warnings; all tests pass (integration tests `ignored`); additive check a no-op (no proto change); contracts valid.

- [ ] **Step 2: Check off the task in `PLAN.md`**

Change the line under Phase 1:

```
- [ ] Timescale writer: consume topics → hypertables (compression policy on)
```

to `- [x] ...` with a short parenthetical noting: all four `md.*` topics → hypertables in `consolidator`, at-least-once (manual-commit + ON CONFLICT), compression after 7 days, verified E2E.

- [ ] **Step 3: Commit**

```bash
git add PLAN.md
git commit -m "docs: check off Timescale writer in PLAN.md"
```

---

## Self-Review

**Spec coverage:**
- Placement (task in consolidator) → Tasks 1–6, main.rs wiring in Task 6. ✓
- Four hypertables (trades/quotes/bars/crypto_mid) → Task 2 schema, Task 3 rows, Task 4 inserts, Task 6 loops. ✓
- sqlx migrations on startup → Task 2 (`run_migrations`) + Task 6 (`main.rs` calls it before spawning). ✓
- Money as NUMERIC, never float → Task 3 (`parse_decimal`), Task 2 (`numeric` columns). ✓
- timestamptz partition col + raw `*_ns` bigint → Task 2 columns, Task 3 `ns_to_ts`. ✓
- `seq` NUMERIC(20,0) lossless uint64 → Task 2 column, Task 3 `Decimal::from(u64)` + test. ✓
- Micro-batching (size or interval) → Task 6 `run_loop` select. ✓
- At-least-once (manual commit after flush, retry batch, ON CONFLICT) → Task 5 (`subscribe_manual`/`commit`), Task 4 (`ON CONFLICT DO NOTHING`), Task 6 (`flush` commits after insert, unbounded retry). ✓
- Per-table metrics → Task 6 `describe_metrics` + counters. ✓
- Config via discrete env vars, secret-safe → Task 1 (`PgConfig`), Task 8 (`PGPASSWORD` secretKeyRef). ✓
- Compression policy on, no retention → Task 2 SQL. ✓
- Unit / integration / E2E testing → Tasks 3 (unit), 2+4 (integration), 7 (E2E). ✓
- Manifests → Task 8. ✓
- Verification gate → Task 9. ✓

**Placeholder scan:** No TBD/TODO; every code step shows complete code; commands have expected output. ✓

**Type consistency:** `TradeRow`/`QuoteRow`/`BarRow`/`CryptoMidRow` field names and types are identical across Tasks 3, 4, 6. `insert_trades`/`insert_quotes`/`insert_bars`/`insert_crypto_mid` signatures match between Task 4 (definition) and Task 6 (`Persistable::insert` callers). `run_migrations` signature matches between Task 2 (def) and Tasks 2/6 (callers). `subscribe_manual`/`commit` match between Task 5 (def) and Task 6 (callers). ✓
