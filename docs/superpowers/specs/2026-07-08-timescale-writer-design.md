# Timescale writer — design

**Date:** 2026-07-08
**Phase:** 1 (data spine) — PLAN.md task "Timescale writer: consume topics → hypertables (compression policy on)"
**Branch:** `phase-1-timescale-writer` (stacked on `phase-1-synth`)

## Goal

Durably persist every normalized market-data message from the bus into
queryable TimescaleDB hypertables — the tick store that backtests, read APIs,
and Grafana dashboards are served from. This is the repo's first database code;
the conventions it establishes (sqlx migrations, decimal-as-`NUMERIC`,
env-driven connection) become the pattern for later DB consumers (e.g.
core-api).

## Placement & shape

A new `persist` module inside `services/consolidator`, spawned from `main.rs`
alongside the existing bar-aggregator task. Consolidator's remit broadens from
"derive reference series from the raw bus" to "derive reference series **and**
durably sink market data." No new service or container image is introduced —
this keeps the settled six-service layout in CLAUDE.md intact and reuses the
established "consolidator hosts bus-consumer tasks" pattern.

## Scope

Persist all four `md.*` topics, one hypertable each:

- `md.trades.v1`  → `md_trades`      (producers today: synth, feed-handlers)
- `md.bars.1m.v1` → `md_bars_1m`     (producer today: the bar aggregator)
- `md.quotes.v1`  → `md_quotes`      (no producer yet — consumer wired, unit-tested)
- `md.crypto_mid.v1` → `md_crypto_mid` (no producer yet — consumer wired, unit-tested)

The quotes and crypto_mid loops are wired now so the schema and row-mapping are
in place and unit-tested; they exercise real data once their phase-1 producers
land (crypto consolidator, quote ingestion).

Out of scope: `oms.order_events.v1` (order path is phase 2), retention/drop
policies, multi-replica writer sharding.

## Schema

One migration, `services/consolidator/migrations/0001_market_hypertables.sql`,
applied on startup via `sqlx::migrate!()`.

Conventions:

- **Money is `NUMERIC`, never float.** Prices/sizes parsed from the wire
  decimal-strings via `marketdata::decimal::parse_decimal` (reject on bad
  input, never coerce through f64).
- The hypertable **partition column is a `timestamptz`** derived from the
  event-nanoseconds, for natural `time_bucket` queries and Grafana.
- The raw `*_ns` values are kept as `bigint` for exactness and latency
  analysis (`ts_recv_ns - ts_event_ns`).
- `source` stored as `smallint` (the proto enum's integer value).
- `seq` (`uint64` on the wire) stored as `NUMERIC(20,0)` — lossless for the
  full `uint64` range (Alpaca trade ids can exceed `i64`).

TimescaleDB requires any unique index to include the partition column, so each
natural key leads with the timestamptz column.

| Table | Partition col | Columns | Natural key (unique) |
|---|---|---|---|
| `md_trades` | `ts_event` | instrument_id, source, ts_event, ts_event_ns, ts_recv_ns, price, size, seq | `(ts_event, instrument_id, source, seq)` |
| `md_quotes` | `ts_event` | instrument_id, source, ts_event, ts_event_ns, ts_recv_ns, bid_px, bid_sz, ask_px, ask_sz, seq | `(ts_event, instrument_id, source, seq)` |
| `md_bars_1m` | `ts_open` | instrument_id, span, source, ts_open, ts_open_ns, open, high, low, close, volume, trade_count | `(ts_open, instrument_id, span, source)` |
| `md_crypto_mid` | `ts` | instrument_id, ts, ts_ns, mid, venue_deviation_bps, venue_count | `(ts, instrument_id)` |

Per table:

- `SELECT create_hypertable('<t>', by_range('<time_col>', INTERVAL '<chunk>'))`
  — chunk interval **1 day** for trades/quotes (high volume), **7 days** for
  bars/crypto_mid.
- `ALTER TABLE <t> SET (timescaledb.compress, timescaledb.compress_segmentby = 'instrument_id')`.
- `SELECT add_compression_policy('<t>', INTERVAL '7 days')`.

No retention/drop policy — this is the backtest tick store; retaining data is
the point. A retention policy is added later only if disk pressure appears.

> **2026-10-14:** retention now exists for the RAW tables only (BACKLOG `F-24`, `services/consolidator/src/retention.rs`): ticks, quotes and mids are dropped after `MD_RETENTION_*_DAYS` (30 in base). Bars, the backtest store, are kept.

## Writer runtime

- One shared `sqlx::PgPool`. `sqlx::migrate!()` runs on boot **before** any
  consumer is started, so the tables exist before the first insert.
- **Four independent persist loops**, one per topic, each on its own consumer
  group (`timescale-writer-trades`, `-quotes`, `-bars`, `-crypto_mid`). Isolated
  from each other and from the aggregator's `consolidator-bars` group.
- **Micro-batching**, off the hot path: each loop buffers mapped rows and
  flushes when it reaches `BATCH_MAX_ROWS` (default 500) **or**
  `FLUSH_INTERVAL` (default 1s) elapses, whichever comes first. A flush is a
  single multi-row `INSERT ... ON CONFLICT DO NOTHING` built with
  `sqlx::QueryBuilder::push_values`.
- **At-least-once durability.** `bus::Consumer` is extended additively with a
  `subscribe_manual` constructor (`enable.auto.commit = false`) and a
  `commit()` method (`commit_consumer_state`). Each persist loop commits offsets
  **only after** a successful flush. A crash between receiving and flushing
  re-reads the un-committed tail on restart; the duplicate rows are absorbed by
  `ON CONFLICT DO NOTHING`. The bar aggregator keeps the existing `subscribe`
  (auto-commit) unchanged.
- **Failure handling:** on a DB/flush error, log, back off, and **retry the
  same batch** — never drop rows and never advance the offset past unwritten
  data. On a consume error, back off (mirrors the aggregator's
  `CONSUME_RETRY`).

### Ordering guarantee for correctness

Within a loop the sequence is strictly: `recv` → buffer → (on threshold)
`flush` → `commit`. The next `recv` only happens after the current message is
buffered, so at flush time the buffer holds exactly the messages received since
the last commit, and committing after the flush advances the offset to exactly
the last durably-written message.

## Configuration

Connection built from discrete env vars into `PgConnectOptions` (avoids baking
a password into a URL string in a manifest):

| Env | Default (dev) | Source in prod |
|---|---|---|
| `PGHOST` | `localhost` | `postgres` (overlay) |
| `PGPORT` | `5432` | overlay |
| `PGUSER` | `trading` | overlay |
| `PGDATABASE` | `trading` | overlay |
| `PGPASSWORD` | `trading` | `trading-secrets` secretKeyRef |
| `TIMESCALE_BATCH_MAX_ROWS` | `500` | overlay |
| `TIMESCALE_FLUSH_INTERVAL_MS` | `1000` | overlay |

New consolidator dependencies: `sqlx` and `chrono` (both already declared in
`[workspace.dependencies]`). `rust_decimal` is already a dependency via
`marketdata`.

## Metrics

Per-table Prometheus counters (label `table`):

- `timescale_rows_written_total{table}`
- `timescale_insert_errors_total{table}`
- `timescale_batch_flush_total{table}`
- `timescale_consume_errors_total{table}`

## Testing

- **Unit** (runs in `cargo test`, no DB): pure row-mapping functions
  (`Trade → row`, `Quote → row`, `Bar → row`, `CryptoMid → row`). Assert
  ns→`timestamptz` conversion, decimal-string→`Decimal` parsing (incl.
  rejection of bad input), `uint64`→`NUMERIC` losslessness, and natural-key
  composition. Covers quotes/crypto_mid mapping even before their producers
  exist.
- **Integration** (env-gated, `#[ignore]` by default so plain `cargo test`
  stays DB-free): against a throwaway TimescaleDB container — run the
  migrations, insert a batch, insert the same batch again, assert exactly one
  row survives (ON CONFLICT dedup) and the hypertable exists
  (`timescaledb_information.hypertables`).
- **E2E:** extend the local Redpanda recipe (see the
  `local-e2e-redpanda-recipe` memory) with a TimescaleDB container; run
  `synth → consolidator`, then `SELECT count(*)` on `md_trades` and
  `md_bars_1m` to confirm rows land.

## Manifests

Add the PG env vars to the `consolidator` container in
`deploy/k8s/base/services.yaml`, with `PGPASSWORD` sourced from the
`trading-secrets` `POSTGRES_PASSWORD` secretKeyRef (the same secret the
`postgres` deployment already uses). `PGHOST=postgres` set in the base since the
in-cluster service is named `postgres`.

## Verification gate (before commit)

`cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D
warnings`, `cargo fmt --all --check`, `python3
scripts/check_proto_additive.py` (no proto change expected — additive check
should be a no-op), `python3 scripts/validate_contracts.py`. Manifests:
`kustomize build` succeeds for all four overlays.
