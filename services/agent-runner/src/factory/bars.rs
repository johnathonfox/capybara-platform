//! Async Timescale-backed bar fetch (design doc Component 2): NOT the
//! backtester's *sync* `BarSource` trait (that would force a `block_on`
//! inside async scheduler code) — a plain async fn the scheduler awaits
//! directly. `md_bars_1m` is read-only here; the consolidator owns the schema
//! (`services/consolidator/src/db.rs`,
//! `services/consolidator/migrations/0001_market_hypertables.sql`) and writes
//! the live path, while `tools/backfill` inserts vendor history under its own
//! `source`. Neither is this module's business — it only reads.
//!
//! Thin wrapper over the shared `marketdata-store` crate (see
//! `docs/superpowers/plans/2026-07-23-timescale-hardening.md` Task 1) — the
//! read-side `PgConfig`/`build_options`/`connect`/`fetch_bars` used to be
//! byte-duplicated here, in `tools/backtester/src/timescale_bars.rs`, and in
//! `services/consolidator/src/db.rs`. This module re-exports the shared
//! `PgConfig`/`connect` unchanged and wraps `fetch_bars` only to map the
//! shared crate's error into this service's `FactoryError::Bars`, so the
//! rest of `factory::` keeps working against one error type.
//!
//! The database name comes from `MARKETDATA_DB` (default `marketdata`), NOT
//! the shared `PGDATABASE` (which the app services set to `trading`). Market
//! data lives in its own database so the consolidator's `sqlx` migrations
//! never collide with core-api's in the `trading` DB; this reader points at
//! that same market-data DB so the factory backtests against the live spine.

pub use marketdata_store::{connect, PgConfig};

use sqlx::postgres::PgPool;

use crate::factory::FactoryError;

/// Fetches 1m bars for `instrument_id`/`span` in `[from_ns, to_ns)`,
/// ordered by `ts_open_ns`. No rows -> `Ok(vec![])` — the scheduler treats
/// that as "skip this brief this cycle", never a crash.
pub async fn fetch_bars(
    pool: &PgPool,
    instrument_id: &str,
    span: &str,
    source: Option<i16>,
    session: common::session::Session,
    from_ns: i64,
    to_ns: i64,
) -> Result<Vec<spec_engine::Bar>, FactoryError> {
    marketdata_store::fetch_bars(pool, instrument_id, span, source, session, from_ns, to_ns)
        .await
        .map_err(|error| FactoryError::Bars(error.to_string()))
}

/// The bars core-api's promotion gate will judge a spec for `instrument_id`
/// on: `[now_ns - lookback, now_ns)`, equities restricted to regular hours.
/// Shared by the scheduled factory and the brief worker, so both pre-gate
/// on the window the gate uses.
///
/// Bars are fetched BEFORE a spec exists, so the session comes from the
/// instrument's asset class rather than the spec's ([`gate_session`]).
pub async fn fetch_gate_window(
    pool: &PgPool,
    instrument_id: &str,
    span: &str,
    source: Option<i16>,
    lookback: std::time::Duration,
    now_ns: i64,
) -> Result<Vec<spec_engine::Bar>, FactoryError> {
    // An embedded constant (`include_str!`): a failure means the binary is
    // broken. Falling back to an empty registry would silently give every
    // equity the unrestricted session, the defect the filter exists to close.
    static REGISTRY: std::sync::OnceLock<contracts::registry::Registry> =
        std::sync::OnceLock::new();
    let registry = REGISTRY.get_or_init(|| {
        contracts::registry::Registry::load_default().expect("embedded instruments.yaml parses")
    });
    let session = gate_session(registry, instrument_id);
    let from_ns = now_ns - lookback.as_nanos() as i64;
    fetch_bars(pool, instrument_id, span, source, session, from_ns, now_ns).await
}

/// The session core-api's gate will judge `instrument_id` on: regular hours
/// for a US equity, unrestricted otherwise. The factory only authors
/// regular-session specs (an extended one cannot be activated, backlog
/// `F-3`), so the regular session is the one the gate will use.
///
/// Through [`Registry::instrument`], not `get`, so a `SYM.US` equity outside
/// the registry (a followed equity, DECISIONS 23) is an equity too. With
/// `get` it fell through to unrestricted, and the pre-check counted
/// extended-hours bars the gate would never use (#255).
///
/// [`Registry::instrument`]: contracts::registry::Registry::instrument
pub fn gate_session(
    registry: &contracts::registry::Registry,
    instrument_id: &str,
) -> common::session::Session {
    match registry.instrument(instrument_id).map(|i| i.asset_class) {
        Some(contracts::registry::AssetClass::UsEquity) => {
            common::session::Session::for_equity(false)
        }
        _ => common::session::Session::Any,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::session::Session;
    use contracts::registry::Registry;

    /// The gate judges equities on regular hours from the spec's asset class
    /// (`core-api/src/strategy_registry/backtest_gate.rs`), and a `SYM.US`
    /// spec is a `us_equity` spec. The pre-check must pick the same bars.
    #[test]
    fn every_equity_is_judged_on_regular_hours_and_crypto_on_all() {
        let r = Registry::load_default().unwrap();
        let regular = Session::for_equity(false);
        assert_eq!(gate_session(&r, "AAPL.US"), regular, "registry equity");
        assert_eq!(gate_session(&r, "NVDA.US"), regular, "followed equity");
        assert_eq!(gate_session(&r, "BRK.B.US"), regular, "share class");
        assert_eq!(gate_session(&r, "BTC-USD.X"), Session::Any, "crypto");
    }

    /// A crypto pair's symbol is not a stock, and neither is a malformed id.
    #[test]
    fn what_is_not_an_equity_is_unrestricted() {
        let r = Registry::load_default().unwrap();
        for id in ["BTCUSD.US", "nvda.US", "NVDA", ""] {
            assert_eq!(gate_session(&r, id), Session::Any, "{id:?}");
        }
    }
}
