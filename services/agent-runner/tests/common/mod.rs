//! Shared harness for `agent-runner`'s Postgres-gated integration tests.
//!
//! Two things live here because both `promote_registry_it.rs` and
//! `factory_schedule_it.rs` need them and a second copy of either would be
//! free to drift: the registry spawned behind core-api's real auth layer, and
//! the `md_bars_1m` fixture the registry's own backtest gate reads.
//!
//! # The bar fixture, and the four constraints it has to satisfy at once
//!
//! `backtest_gate::recompute_via_env` re-runs the strategy itself before it
//! will approve anything (`R-BL4`), and it does so on ITS terms, not the
//! submitter's. Every earlier attempt at this fixture satisfied some of what
//! that implies and broke the rest (`F-12`), so they are spelled out:
//!
//! 1. **The spec's symbol, not the strategy id.** The gate resolves the
//!    instrument from the stored spec (`backtester::resolve_single_symbol`).
//!    Bars seeded under the strategy id are invisible to it.
//! 2. **The marketdata database, not the registry's.** Bars live in
//!    `MARKETDATA_DB`, a different database from `strategies`. This module
//!    connects through `marketdata_store::PgConfig::from_env()` — the same
//!    resolution the code under test uses — so the fixture cannot seed a
//!    database the gate does not read.
//! 3. **Anchored to the wall clock.** The gate's window is
//!    `[now_unix_ns() - 30d, now_unix_ns())`. A fixture pinned to a fixed date
//!    ages out of it: a January series was measured finding 0 bars in
//!    September, and one anchored at the epoch (`10 * DAY_NS`) never had a
//!    chance.
//! 4. **>= `min_bars` REGULAR-HOURS bars that still roll up into enough days
//!    to trade.** The gate needs 500 raw 1m bars *after*
//!    `Session::UsRegularHours` filtering, and then rolls them to the spec's
//!    `1d` timeframe — so 500 bars packed into two sessions become two daily
//!    candles and no `sma_cross(2,3)` can trade. The seeder takes both numbers
//!    explicitly for that reason.
//!
//! **Do not answer a failure here by lowering `PROMOTION_BACKTEST_MIN_BARS` or
//! `PROMOTION_MIN_TRADES`.** Those thresholds are the gate doing its job; a
//! fixture that needs them relaxed is a fixture that is not exercising the
//! gate.

#![allow(dead_code)]

use rust_decimal::Decimal;
use sqlx::postgres::PgPool;
use sqlx::types::chrono::{DateTime, Utc};

/// The service bearer both the harness and its clients use.
///
/// Set per-process rather than read from the environment, so the suite does
/// not depend on the ambient shell.
pub const TEST_SERVICE_TOKEN: &str = "test-service-token";

/// Spawn the strategy registry behind core-api's REAL auth layer.
///
/// Mounting the bare router was the first half of `F-12`. Without
/// `require_auth` nothing injects an `AuthedUser`, so the registry's write
/// guard correctly answered 403 to every write — and all three of this
/// package's ignored tests failed on it.
///
/// Asserting against the 403 would have been the other option and is the wrong
/// one: it would pin a test to the absence of a layer production always has,
/// so the guard's real behaviour — a service token being ACCEPTED — would stay
/// untested forever.
pub async fn spawn_registry(pool: PgPool) -> String {
    let app =
        core_api::strategy_registry::router(core_api::strategy_registry::StrategyRegistryState {
            pool: pool.clone(),
            bot_followed_equities: false,
        })
        .layer(axum::middleware::from_fn_with_state(
            core_api::auth::session::AuthMwState {
                pool,
                csrf_exempt_prefixes: std::sync::Arc::new(vec![]),
                bot_service_token: std::sync::Arc::new(Some(TEST_SERVICE_TOKEN.to_string())),
                read_service_token: std::sync::Arc::new(None),
            },
            core_api::auth::session::require_auth,
        ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

/// The registry plus core-api's `/briefs` routes (DECISIONS 22), behind the
/// same real auth layer, for the brief worker's end-to-end test.
pub async fn spawn_core_api_with_briefs(pool: PgPool) -> String {
    let briefs = core_api::briefs::router(core_api::briefs::BriefsState {
        pool: pool.clone(),
        cfg: std::sync::Arc::new(core_api::briefs::BriefsConfig::from_env()),
        registry: std::sync::Arc::new(contracts::registry::Registry::load_default().unwrap()),
        assets: core_api::risk::asset::AssetLookup::Unchecked,
        followed: std::sync::Arc::new(core_api::followed::FollowedConfig {
            cap: 20,
            bot_followed_equities: false,
        }),
    });
    let app =
        core_api::strategy_registry::router(core_api::strategy_registry::StrategyRegistryState {
            pool: pool.clone(),
            bot_followed_equities: false,
        })
        .merge(briefs)
        .layer(axum::middleware::from_fn_with_state(
            core_api::auth::session::AuthMwState {
                pool,
                csrf_exempt_prefixes: std::sync::Arc::new(vec![]),
                bot_service_token: std::sync::Arc::new(Some(TEST_SERVICE_TOKEN.to_string())),
                read_service_token: std::sync::Arc::new(None),
            },
            core_api::auth::session::require_auth,
        ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

/// Connect to the **marketdata** database the gate reads.
///
/// Deliberately `marketdata_store::PgConfig::from_env()` and not a second
/// `*_TEST_URL`: the fixture and the code under test then resolve the same
/// database by construction, which is the failure mode constraint 2 above
/// describes. Point the suite at a throwaway Postgres with
/// `PGHOST`/`PGPORT`/`PGUSER`/`PGPASSWORD` and `MARKETDATA_DB`.
pub async fn marketdata_pool() -> PgPool {
    let pool = marketdata_store::connect(&marketdata_store::PgConfig::from_env())
        .await
        .expect(
            "connect to MARKETDATA_DB — set PGHOST/PGPORT/PGUSER/PGPASSWORD and MARKETDATA_DB \
             to the throwaway Postgres",
        );
    ensure_md_bars_1m_table(&pool).await;
    pool
}

/// `CREATE TABLE IF NOT EXISTS` is NOT safe against concurrent callers in
/// Postgres — two sessions can both pass the existence check before either
/// commits, and the loser gets a duplicate-key error on `pg_type` (SQLSTATE
/// `23505`) instead of a clean no-op. Cargo runs each `tests/*.rs` as its own
/// binary and runs those binaries in PARALLEL — `--test-threads=1` bounds
/// threads within one binary and does nothing across them — so two of this
/// package's suites really can reach here at the same moment. Swallow exactly
/// that race outcome.
///
/// A plain table, not a hypertable: `fetch_bars` only issues a plain `SELECT`,
/// so the throwaway Postgres needs no TimescaleDB extension.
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

pub async fn cleanup_bars(pool: &PgPool, instrument_id: &str) {
    sqlx::query("DELETE FROM md_bars_1m WHERE instrument_id = $1")
        .bind(instrument_id)
        .execute(pool)
        .await
        .unwrap();
}

const MINUTE_NS: i64 = 60_000_000_000;

/// How far back the seeder may look for session days.
///
/// Shorter than the gate's own 30-day lookback ON PURPOSE. The gate reads its
/// window from `now_unix_ns()` at request time, a moment strictly after the
/// `now_ns` the seeder read, so a fixture that filled the full 30 days would
/// put its oldest bars within seconds of falling out of the window it is meant
/// to sit inside. Five days of slack costs nothing — the series needs about
/// eight calendar days.
const SEED_WINDOW_NS: i64 = 25 * 24 * 60 * MINUTE_NS;

/// The regular-hours minutes in `[now_ns - SEED_WINDOW_NS, now_ns)`, grouped
/// into consecutive Eastern session days, oldest first.
///
/// Membership is decided by `Session::UsRegularHours::admits` — the exact
/// predicate `marketdata_store::fetch_bars` filters with — rather than by
/// arithmetic on 09:30 ET. That is the point: a hand-rolled window would be a
/// second definition of the session, free to disagree about DST or a weekend,
/// and a fixture the reader then silently drops is indistinguishable from a
/// gate that is broken.
///
/// The session day containing `now_ns` is excluded: it is in progress or still
/// ahead, so it would contribute a short day (or none) depending on the hour
/// the suite happens to run.
fn regular_hours_session_days(now_ns: i64) -> Vec<(i32, Vec<i64>)> {
    let start = now_ns - SEED_WINDOW_NS;
    let start = start - start.rem_euclid(MINUTE_NS);
    let today = common::session::us_session_date(now_ns);

    let mut days: Vec<(i32, Vec<i64>)> = Vec::new();
    let mut ts = start;
    while ts < now_ns {
        if common::session::Session::UsRegularHours.admits(ts) {
            if let Some(day) = common::session::us_session_date(ts) {
                if Some(day) != today {
                    match days.last_mut() {
                        Some((last, minutes)) if *last == day => minutes.push(ts),
                        _ => days.push((day, vec![ts])),
                    }
                }
            }
        }
        ts += MINUTE_NS;
    }
    days
}

/// Seed one completed regular-hours session day per entry in `closes`, each
/// day holding `bars_per_day` 1m bars at that day's price, ending on the most
/// recent completed session before now.
///
/// Every bar of a day carries the same price, so the `1d` roll-up
/// (open=first, high=max, low=min, close=last) reduces the day to a single
/// candle with `open == high == low == close` — exactly the shape the
/// hand-checked in-memory fixtures in `pipeline_to_report_it.rs` and
/// `promote_registry_it.rs` use. The daily series a strategy sees here is
/// therefore the same one those tests prove the gate's verdict against, and
/// `closes.len() * bars_per_day` is the raw bar count the `min_bars` floor
/// sees.
///
/// `volume` is 1, never 0: the backtester treats a zero-volume bar as
/// "nothing traded" and fills nothing against it, so a zero-volume series
/// backtests to no trades and fails the `min_trades` gate for a reason that
/// has nothing to do with the strategy.
pub async fn seed_regular_hours_days(
    pool: &PgPool,
    instrument_id: &str,
    closes: &[&str],
    bars_per_day: usize,
) {
    let now_ns = common::time::now_unix_ns();
    let days = regular_hours_session_days(now_ns);
    assert!(
        days.len() >= closes.len(),
        "only {} completed session days in the seed window, need {}",
        days.len(),
        closes.len(),
    );

    for ((_, minutes), close) in days[days.len() - closes.len()..].iter().zip(closes) {
        assert!(
            minutes.len() >= bars_per_day,
            "session day has {} regular-hours minutes, need {bars_per_day}",
            minutes.len(),
        );
        seed_day(pool, instrument_id, &minutes[..bars_per_day], close).await;
    }
}

/// One multi-row insert per day rather than one per bar — a 500-bar fixture is
/// 500 round trips otherwise, on every run of every test that needs it.
async fn seed_day(pool: &PgPool, instrument_id: &str, minutes: &[i64], close: &str) {
    let price: Decimal = close.parse().expect("fixture price parses");
    let timestamps: Vec<DateTime<Utc>> = minutes.iter().map(|ns| to_timestamptz(*ns)).collect();
    sqlx::query(
        "INSERT INTO md_bars_1m \
           (ts_open, instrument_id, span, source, ts_open_ns, open, high, low, close, volume, trade_count) \
         SELECT ts, $3, '1m', 0, ns, $4, $4, $4, $4, 1, 1 \
         FROM unnest($1::timestamptz[], $2::bigint[]) AS t(ts, ns) \
         ON CONFLICT (ts_open, instrument_id, span, source) DO NOTHING",
    )
    .bind(&timestamps)
    .bind(minutes)
    .bind(instrument_id)
    .bind(price)
    .execute(pool)
    .await
    .unwrap();
}

fn to_timestamptz(ts_ns: i64) -> DateTime<Utc> {
    let secs = ts_ns.div_euclid(1_000_000_000);
    let nsecs = ts_ns.rem_euclid(1_000_000_000) as u32;
    DateTime::<Utc>::from_timestamp(secs, nsecs).unwrap()
}
