//! Postgres-gated end-to-end: seeded `md_bars_1m` bars -> `run_cycle` (mock
//! LLM, `AGENT_SUBMIT_ENABLED` armed) -> a REAL registry write. Proves the
//! whole chain from Timescale bars through to a `strategies` row, not just
//! each piece in isolation (`bars.rs`'s own Postgres-gated tests prove
//! `fetch_bars` alone; `promote_registry_it.rs` proves the registry client
//! alone). Shares its harness with `promote_registry_it.rs` — see `common`.
//!
//! # Two pools, wired the way production wires them
//!
//! `FactoryDeps::pool` is the **marketdata** pool, not the registry's:
//! `main.rs` builds it from `factory::bars::PgConfig::from_env()`, which
//! resolves `MARKETDATA_DB`. This test used to hand it the registry pool and
//! seed bars there, which meant the factory read its bars from one database
//! while the registry's own backtest gate read from another — so the gate
//! found nothing and refused every approval (`F-12`). Both now read the same
//! database, which is the only arrangement that can prove the chain end to
//! end.
//!
//! Run with a throwaway postgres:16 holding both databases:
//! ```text
//! SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//! PGHOST=localhost PGPORT=55432 PGUSER=trading PGPASSWORD=trading \
//! MARKETDATA_DB=marketdata \
//!   cargo test -p agent-runner --test factory_schedule_it -- --ignored
//! ```

use std::time::Duration;

use agent_runner::factory::{run_cycle, FactoryDeps, FactoryScheduleConfig, ScheduledBrief};
use agent_runner::promote::{HttpRegistryClient, PromoteConfig};
use agent_runner::prompts::PromptStore;
use llm::{MockProvider, NoopSleeper, Router, RouterConfig, Tier, TierPrice};
use rust_decimal::Decimal;
use sqlx::postgres::PgPoolOptions;

mod common;

use common::{
    cleanup_bars, marketdata_pool, seed_regular_hours_days, spawn_registry, TEST_SERVICE_TOKEN,
};

/// The instrument the brief analyses, the spec trades, and the gate therefore
/// fetches bars for — one symbol through the whole chain, which is the point
/// of the test. A REAL registry instrument
/// (`contracts/registry/instruments.yaml`): `run_cycle` looks the brief up
/// there to decide which session to fetch, and an unknown id silently takes
/// the unrestricted `Session::Any` path, judging the spec on bars the gate
/// would later exclude.
///
/// `MSFT.US` rather than `AAPL.US` because `promote_registry_it.rs` owns that
/// one, and cargo runs the two test binaries in PARALLEL against a single
/// database — `--test-threads=1` bounds threads within a binary, not across
/// them, so a shared symbol would have each suite's cleanup deleting the
/// other's bars mid-run.
const FIXTURE_SYMBOL: &str = "MSFT.US";

/// See `promote_registry_it.rs`'s constants of the same name for why the
/// series runs twice and why the day/bar split is what it is: 12 x 45 = 540
/// raw 1m bars clearing the 500-bar floor, rolling up into 12 daily candles.
const FIXTURE_CLOSES: &[&str] = &[
    "12.0", "10.0", "10.0", "12.0", "11.4", "13.0", "12.0", "10.0", "10.0", "12.0", "11.4", "13.0",
];
const FIXTURE_BARS_PER_DAY: usize = 45;

/// The brief's objective. A constant because it is an INPUT to the strategy id
/// the registry stores — see [`registered_strategy_id`].
const OBJECTIVE: &str = "trend continuation on daily bars";

/// The id the registry will actually hold this strategy under.
///
/// **Not the spec id the model emitted.** `pipeline::run` overwrites whatever
/// the architect chose with `lineage::lineage_id(instrument, objective,
/// explicit)`, so that successive cycles stack versions on one lineage instead
/// of minting a fresh one-version strategy every run. A test that looks the
/// row up under the mock's spec id therefore finds nothing, however well the
/// rest of the chain worked — which is exactly what happened here: the final
/// `get_by_id` assertion could not have passed since lineage ids landed.
///
/// Derived by CALLING the same function rather than hardcoding the digest, so
/// a change to the id scheme moves this test with it instead of leaving it
/// asserting on a string the code no longer produces.
fn registered_strategy_id() -> String {
    agent_runner::pipeline::lineage::lineage_id(FIXTURE_SYMBOL, OBJECTIVE, None)
}

/// The registry's database — `strategies` and `strategy_promotions`. Bars do
/// NOT live here; see the module doc.
async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    core_api::oms::db::run_migrations(&pool).await.unwrap();
    pool
}

/// Per-id cleanup, NOT a table-wide `TRUNCATE` — see `promote_registry_it.rs`'s
/// own doc comment on why (a shared `TRUNCATE` races with other
/// concurrently-running `#[ignore]`d tests in this crate). Child table first
/// for the FK. Bars are cleaned separately, against the other pool.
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

fn test_router_config() -> RouterConfig {
    RouterConfig {
        token_floor_frontier: 1024,
        token_floor_cheap: 256,
        max_retries: 3,
        retry_backoff_ms: 0,
        cot_start: "<think>".to_string(),
        cot_end: "</think>".to_string(),
        price_frontier: TierPrice {
            input_per_1k: Decimal::ZERO,
            output_per_1k: Decimal::ZERO,
        },
        price_cheap: TierPrice {
            input_per_1k: Decimal::ZERO,
            output_per_1k: Decimal::ZERO,
        },
    }
}

fn happy_path_provider(id: &str) -> MockProvider {
    let spec_json = format!(
        r#"{{
  "spec_version": "0.1",
  "id": "{id}",
  "universe": {{ "asset_class": "us_equity", "symbols": ["{FIXTURE_SYMBOL}"] }},
  "data": ["bars_1m"],
  "signals": [{{ "id": "fast_slow", "type": "sma_cross", "fast": 2, "slow": 3 }}],
  "entry": {{ "rule": "all_signals", "order_type": "market" }},
  "exit": {{ "stop_loss_pct": 4.0, "take_profit_pct": 6.0 }},
  "sizing": {{ "method": "fixed_fraction", "position_pct": 25.0 }},
  "risk": {{ "max_positions": 5, "max_gross_exposure": 1.25, "daily_loss_kill_pct": 5.0, "max_drawdown_kill_pct": 25.0 }},
  "schedule": {{ "evaluate": "on_bar_close", "timeframe": "1d" }}
}}"#
    );
    let envelope =
        format!(r#"{{"spec": {spec_json}, "stated_metrics": {{"risk_reward": "1.5"}}}}"#);
    MockProvider::default()
        .with_fixture(
            "analyst",
            Tier::Cheap,
            r#"{"thesis": "trend continuation", "key_levels": ["11"], "confidence": 0.6}"#,
        )
        .with_fixture(
            "debate_bull",
            Tier::Cheap,
            r#"{"argument": "momentum favors longs"}"#,
        )
        .with_fixture(
            "debate_bear",
            Tier::Cheap,
            r#"{"argument": "thin volume, watch for reversal"}"#,
        )
        .with_fixture(
            "debate_judge",
            Tier::Cheap,
            r#"{"synthesis": "modest long bias"}"#,
        )
        .with_fixture("architect", Tier::Frontier, envelope)
        .with_fixture("risk_critic", Tier::Frontier, r#"{"verdict": "approve"}"#)
}

fn real_prompts() -> PromptStore {
    PromptStore::load(concat!(env!("CARGO_MANIFEST_DIR"), "/prompts"))
}

#[tokio::test]
#[ignore]
async fn run_cycle_armed_registers_and_promotes_a_pass_strategy_end_to_end() {
    let id = registered_strategy_id();
    let pool = pool().await;
    cleanup(&pool, &id).await;

    // Bars go in the MARKETDATA database under the SPEC'S symbol, because that
    // is where both readers look: the factory's own `fetch_bars` (its pool is
    // this one, as in production) and core-api's backtest gate, which
    // re-derives the instrument from the stored spec. Seeding them beside the
    // registry rows under the strategy id — as this test used to — puts them
    // somewhere neither reader looks.
    let md = marketdata_pool().await;
    cleanup_bars(&md, FIXTURE_SYMBOL).await;
    seed_regular_hours_days(&md, FIXTURE_SYMBOL, FIXTURE_CLOSES, FIXTURE_BARS_PER_DAY).await;

    let base_url = spawn_registry(pool.clone()).await;
    let client = HttpRegistryClient::new(base_url, TEST_SERVICE_TOKEN.to_string());
    let promote_cfg = PromoteConfig::resolve(
        true,
        Some(TEST_SERVICE_TOKEN.to_string()),
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    // The mock architect emits this id, but `pipeline::run` overwrites it with
    // the lineage id regardless — they are the same string here only so the
    // fixture reads honestly.
    let router = Router::new(happy_path_provider(&id), test_router_config(), NoopSleeper);

    let deps = FactoryDeps {
        router,
        prompts: real_prompts(),
        // The MARKETDATA pool, matching `main.rs` — see the module doc.
        pool: md.clone(),
        client,
        promote_cfg,
        schedule: vec![ScheduledBrief {
            instrument_id: FIXTURE_SYMBOL.to_string(),
            objective: OBJECTIVE.to_string(),
            strategy_id: None,
            long_only: false,
        }],
        cfg: FactoryScheduleConfig {
            interval: Duration::from_secs(3600),
            lookback: Duration::from_secs(30 * 86_400),
            span: "1m".to_string(),
            schedule_path: "unused-in-this-test".to_string(),
        },
    };

    // The WALL CLOCK, not a synthetic epoch offset. The factory takes its
    // `now_ns` as an argument, but core-api's gate reads its own from
    // `common::time::now_unix_ns()` — so a fixture the factory can see and the
    // gate cannot is exactly what a fixed `now_ns` produces. The seeder
    // anchors the bars to the same clock for the same reason.
    // `::common` — the `mod common` above shadows the crate of that name at
    // this file's root.
    let stats = run_cycle(&deps, ::common::time::now_unix_ns()).await;

    // Submission is ARMED here against a real registry, so this counts what
    // the registry decided — not what the factory's advisory pre-gate thought.
    // Compared whole rather than field by field: a cycle that goes wrong
    // increments a DIFFERENT counter, and `assert_eq!(stats.approved, 1)`
    // reports only "0 != 1" while the answer — rejected? skipped? error? — sits
    // in the struct it did not print.
    assert_eq!(
        stats,
        agent_runner::factory::CycleStats {
            approved: 1,
            rejected: 0,
            dry_run: 0,
            error: 0,
            skipped: 0,
        },
    );

    let rows = core_api::strategy_registry::db::get_by_id(&pool, &id)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1, "no strategy stored under lineage id {id}");
    assert_eq!(
        rows[0].status,
        core_api::strategy_registry::db::StrategyStatus::Approved
    );

    cleanup(&pool, &id).await;
    cleanup_bars(&md, FIXTURE_SYMBOL).await;
}
