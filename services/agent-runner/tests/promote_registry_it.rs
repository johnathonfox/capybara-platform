//! Postgres-gated: `HttpRegistryClient` against a REAL `core-api`
//! `strategy_registry::router`, backed by a real test Postgres — proves the
//! whole chain (client request -> HTTP -> handler -> `db::insert_candidate`
//! / `db::record_promotion`) writes correctly, not just that the request is
//! shaped right (`client.rs`'s own tests prove that half with a stub
//! server).
//!
//! `core-api` is a dev-dependency of `agent-runner` ONLY (see
//! `services/agent-runner/Cargo.toml`'s `[dev-dependencies]`) — it is never
//! a production dependency, so this does not put core-api's HTTP surface on
//! agent-runner's runtime dependency graph, and core-api itself has no
//! dependency on `llm`, so the CI boundary test
//! (`crates/llm/tests/boundary.rs`) is unaffected.
//! The registry is mounted behind core-api's REAL auth layer (see
//! `common::spawn_registry`), so the write guard is exercised as production
//! wires it rather than bypassed.
//!
//! Two databases are in play and they are not interchangeable: `strategies`
//! and `strategy_promotions` live in the registry's own database
//! (`SUBMIT_TEST_URL`), while the bars core-api's backtest gate re-runs the
//! strategy over live in `MARKETDATA_DB`. Seeding the second is what the
//! approval test needs and what `F-12` was about; `common`'s module doc has
//! the full set of constraints.
//!
//! Run with a throwaway postgres:16 holding both databases:
//! ```text
//! SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//! PGHOST=localhost PGPORT=55432 PGUSER=trading PGPASSWORD=trading \
//! MARKETDATA_DB=marketdata \
//!   cargo test -p agent-runner --test promote_registry_it -- --ignored
//! ```

use agent_runner::promote::client::RegistryClient;
use agent_runner::promote::{HttpRegistryClient, RemoteStatus};
use backtester::BacktestConfig;
use contracts::spec::{
    AnySpec, DataFeed, Entry, EntryRule, Evaluate, Exit, OrderType, Risk, Schedule, Signal, Sizing,
    SpecAssetClass, StrategySpec, Timeframe, Universe, UniverseStatic,
};
use promotion::check::GateConfig;
use promotion::claims::StatedMetrics;
use rust_decimal::Decimal;
use sqlx::postgres::PgPoolOptions;

mod common;

use common::{
    cleanup_bars, marketdata_pool, seed_regular_hours_days, spawn_registry, TEST_SERVICE_TOKEN,
};

/// The symbol both specs in this file trade, and the one the gate therefore
/// fetches bars for. A REAL registry instrument (`contracts/registry/
/// instruments.yaml`), because the factory suite's own fixture holds
/// `MSFT.US` and cargo runs the two test binaries in parallel against one
/// database — a shared symbol would have each suite's cleanup deleting the
/// other's bars mid-run.
const FIXTURE_SYMBOL: &str = "AAPL.US";

/// Daily closes the gate's own backtest sees after the `1d` roll-up: the
/// hand-checked `sma_cross(2,3)` series the in-memory fixtures below use, run
/// through TWICE, so core-api reaches its verdict over the shape those
/// assertions already pin.
///
/// Twice rather than once for margin on `min_trades`. One pass produces
/// exactly ONE completed round trip, which clears the default floor of 1 by
/// nothing at all — and this repository has already shipped a `min_trades` of
/// 10 in its k3d ConfigMap, so a fixture sitting exactly on the default is one
/// stray environment variable from failing for a reason unrelated to what it
/// tests. Measured: 2 trades, Sharpe 7.70, max drawdown 0.005%, total return
/// 7.12% (2026-09-06).
const FIXTURE_CLOSES: &[&str] = &[
    "12.0", "10.0", "10.0", "12.0", "11.4", "13.0", "12.0", "10.0", "10.0", "12.0", "11.4", "13.0",
];

/// 12 days x 45 = 540 raw 1m bars, clearing `VerifyConfig::min_bars` (500)
/// while still rolling up into 12 daily candles. Both halves matter: bars
/// enough to satisfy the floor, spread over days enough to trade — the trap
/// that made every earlier attempt at this fixture fail one constraint while
/// fixing another. 45 minutes from 09:30 ET ends at 10:15, well inside the
/// session, and 12 session days span about 16 calendar days, well inside the
/// seeder's 25-day window.
const FIXTURE_BARS_PER_DAY: usize = 45;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    core_api::oms::db::run_migrations(&pool).await.unwrap();
    pool
}

/// Per-id cleanup, NOT a table-wide `TRUNCATE`: the harness runs this
/// binary's `#[ignore]`d tests concurrently (no `--test-threads=1`), so a
/// shared `TRUNCATE` can wipe another still-running test's rows out from
/// under it between its insert/promote and its final `get_by_id` read.
/// Scoping the delete to this test's own `id` makes the two tests fully
/// independent under concurrent execution. Child table first for the FK
/// (`strategy_promotions (id, version)` references `strategies (id,
/// version)`).
async fn cleanup(pool: &sqlx::PgPool, id: &str) {
    sqlx::query("DELETE FROM strategy_promotions WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM strategies WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
}

/// Same geometry-clean shape used throughout slice Q's other tests:
/// stop=4%, take_profit=6% (R:R=1.5, clears the default 1.5 floor),
/// FixedFraction 25%, 5 max_positions (gross_exposure=1.25 == the declared
/// 1.25 cap), kill switches in bounds.
fn geometry_clean_spec(id: &str) -> AnySpec {
    AnySpec::V1(StrategySpec {
        spec_version: "0.1".to_string(),
        id: id.to_string(),
        name: None,
        notes: None,
        universe: Universe::Static(UniverseStatic {
            asset_class: SpecAssetClass::UsEquity,
            symbols: vec![FIXTURE_SYMBOL.to_string()],
        }),
        data: vec![DataFeed::Bars1m],
        signals: vec![Signal::SmaCross {
            id: "fast_slow".to_string(),
            fast: 2,
            slow: 3,
        }],
        entry: Entry {
            rule: EntryRule::AllSignals,
            order_type: OrderType::Market,
            limit_offset_bps: None,
        },
        exit: Exit {
            stop_loss_pct: 4.0,
            take_profit_pct: Some(6.0),
            trailing_stop_pct: None,
            time_stop_bars: None,
            atr: None,
        },
        sizing: Sizing::FixedFraction { position_pct: 25.0 },
        risk: Risk {
            max_positions: 5,
            max_gross_exposure: 1.25,
            daily_loss_kill_pct: 5.0,
            max_drawdown_kill_pct: 25.0,
            venue_deviation_max_bps: None,
        },
        schedule: Schedule {
            sessions: Default::default(),
            evaluate: Evaluate::OnBarClose,
            timeframe: Timeframe::D1,
        },
    })
}

const DAY_NS: i64 = 86_400_000_000_000;

fn bar(ts_ns: i64, price: &str) -> spec_engine::Bar {
    let p: Decimal = price.parse().unwrap();
    spec_engine::Bar {
        ts_ns,
        open: p,
        high: p,
        low: p,
        close: p,
        // Non-zero: a zero-volume bar is now "nothing traded" and
        // fills nothing (backtester's volume gate).
        volume: Decimal::ONE,
    }
}

fn one_trade_bars() -> Vec<spec_engine::Bar> {
    [
        (0, "12.0"),
        (DAY_NS, "10.0"),
        (2 * DAY_NS, "10.0"),
        (3 * DAY_NS, "12.0"),
        (4 * DAY_NS, "11.4"),
        (5 * DAY_NS, "13.0"),
    ]
    .into_iter()
    .map(|(ts, price)| bar(ts, price))
    .collect()
}

fn flat_bars() -> Vec<spec_engine::Bar> {
    (0..5).map(|i| bar(i * DAY_NS, "10.0")).collect()
}

#[tokio::test]
#[ignore]
async fn register_then_submit_a_pass_report_transitions_the_row_to_approved() {
    const ID: &str = "promote-registry-it-pass";
    let pool = pool().await;
    cleanup(&pool, ID).await;

    // The gate will re-run this spec itself before approving it, over bars it
    // fetches from the MARKETDATA database for the SPEC'S symbol — not the
    // report submitted below, and not the strategy id. Without these, the
    // outcome is `InsufficientBars`, which does not permit a pass, and the row
    // lands `Rejected` with a perfectly good report attached (`F-12`).
    let md = marketdata_pool().await;
    seed_regular_hours_days(&md, FIXTURE_SYMBOL, FIXTURE_CLOSES, FIXTURE_BARS_PER_DAY).await;

    let base_url = spawn_registry(pool.clone()).await;
    let client = HttpRegistryClient::new(base_url, TEST_SERVICE_TOKEN.to_string());

    let spec = geometry_clean_spec(ID);
    let claims = StatedMetrics {
        risk_reward: Some(Decimal::new(15, 1)),
        expected_return_pct: None,
        max_loss_pct: None,
    };
    let report = agent_runner::promote::run_and_fold(
        &spec,
        &claims,
        &one_trade_bars(),
        &BacktestConfig {
            capital: Decimal::from(100_000),
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
            extended_slippage_bps: Decimal::ZERO,
            equity_fee_bps: None,
            equity_slippage_bps: None,
        },
        &GateConfig::default(),
    )
    .unwrap();
    assert_eq!(report.gate.verdict, promotion::check::Verdict::Pass);

    let registered = client.register(&spec).await.unwrap();
    assert_eq!(registered.id, ID);
    assert_eq!(registered.version, 1);

    let mut report = report;
    report.version = Some(registered.version);
    let status = client
        .submit_promotion(&registered.id, registered.version, &report)
        .await
        .unwrap();
    assert_eq!(status, RemoteStatus::Approved);

    // Prove the DB actually transitioned, not just that the HTTP call
    // returned 200 — read straight off core-api's own db module.
    let rows = core_api::strategy_registry::db::get_by_id(&pool, ID)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].status,
        core_api::strategy_registry::db::StrategyStatus::Approved
    );

    // An `Approved` status alone cannot distinguish "core-api ran the strategy
    // and it passed" from "core-api approved without measuring anything", and
    // those were confused for weeks: unverified submitter numbers sat in
    // `report->'backtest'` and ranked on the leaderboard. So assert the
    // handler's own rewrite happened — `backtest` holds CORE-API's run,
    // `claimed_backtest` preserves the submitter's — and that the run actually
    // traded. `num_trades >= 1` is the `min_trades` gate's input; a zero here
    // would mean the bars reached the gate but the roll-up left nothing to
    // trade on.
    let promotion = latest_promotion_report(&pool, ID, registered.version).await;
    let verified = promotion
        .get("backtest")
        .expect("handler stores its own verified backtest");
    assert!(
        verified["num_trades"].as_u64().unwrap() >= 1,
        "core-api's own backtest traded nothing: {verified}",
    );
    assert!(
        promotion.get("claimed_backtest").is_some(),
        "the submitter's block must be preserved for audit, not discarded",
    );

    cleanup(&pool, ID).await;
    cleanup_bars(&md, FIXTURE_SYMBOL).await;
}

/// The stored promotion report for `(id, version)`.
///
/// Read straight out of `strategy_promotions` rather than from the HTTP
/// response: the response carries only a status, and what this file needs to
/// prove is what core-api WROTE.
async fn latest_promotion_report(pool: &sqlx::PgPool, id: &str, version: i32) -> serde_json::Value {
    sqlx::query_scalar::<_, serde_json::Value>(
        "SELECT report FROM strategy_promotions \
         WHERE id = $1 AND version = $2 ORDER BY promotion_id DESC LIMIT 1",
    )
    .bind(id)
    .bind(version)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
#[ignore]
async fn register_then_submit_a_fail_report_transitions_the_row_to_rejected() {
    const ID: &str = "promote-registry-it-fail";
    let pool = pool().await;
    cleanup(&pool, ID).await;
    let base_url = spawn_registry(pool.clone()).await;
    let client = HttpRegistryClient::new(base_url, TEST_SERVICE_TOKEN.to_string());

    let spec = geometry_clean_spec(ID);
    let claims = StatedMetrics {
        risk_reward: Some(Decimal::new(15, 1)),
        expected_return_pct: None,
        max_loss_pct: None,
    };
    // Flat bars -> zero trades -> fails the backtest gate, even though
    // geometry passes cleanly.
    let report = agent_runner::promote::run_and_fold(
        &spec,
        &claims,
        &flat_bars(),
        &BacktestConfig {
            capital: Decimal::from(100_000),
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
            extended_slippage_bps: Decimal::ZERO,
            equity_fee_bps: None,
            equity_slippage_bps: None,
        },
        &GateConfig::default(),
    )
    .unwrap();
    assert_eq!(report.gate.verdict, promotion::check::Verdict::Fail);

    let registered = client.register(&spec).await.unwrap();
    let mut report = report;
    report.version = Some(registered.version);
    let status = client
        .submit_promotion(&registered.id, registered.version, &report)
        .await
        .unwrap();
    assert_eq!(status, RemoteStatus::Rejected);

    let rows = core_api::strategy_registry::db::get_by_id(&pool, ID)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].status,
        core_api::strategy_registry::db::StrategyStatus::Rejected
    );
}
