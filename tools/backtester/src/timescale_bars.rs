//! Async Timescale-backed bar fetch — an alternative to `bars::NdjsonBarSource`
//! for driving the backtester off the live `md_bars_1m` hypertable instead of
//! a captured NDJSON file. Deliberately NOT an impl of the `BarSource` trait
//! (`bars.rs`): that trait is synchronous, and wrapping this in `block_on`
//! would be the wrong shape for an already-async caller. Instead this is a
//! plain async fn `main.rs` awaits directly under `#[tokio::main]`, then
//! feeds the resulting `Vec<spec_engine::Bar>` straight into the existing
//! `run_backtest(spec, &[Bar], cfg)` slice API — no other code path changes.
//!
//! Thin wrapper over the shared `marketdata-store` crate (see
//! `docs/superpowers/plans/2026-07-23-timescale-hardening.md` Task 1) — this
//! module used to duplicate the same `PgConfig`/`connect`/`fetch_bars` byte
//! for byte with `services/agent-runner/src/factory/bars.rs` and the read
//! half of `services/consolidator/src/db.rs`. Re-exported here unchanged so
//! `main.rs`'s `timescale_bars::{PgConfig, connect, fetch_bars}` call sites
//! keep working without modification.
//!
//! The database name comes from `MARKETDATA_DB` (default `marketdata`), NOT
//! the shared `PGDATABASE` (which app services set to `trading`) — market
//! data lives in its own database (CLAUDE.md, docs/legacy lessons).

pub use marketdata_store::{
    build_options, connect, fetch_bars, MarketDataStoreError as TimescaleBarsError, PgConfig,
};
