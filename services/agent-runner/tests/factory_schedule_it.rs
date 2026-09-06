//! Postgres-gated end-to-end: seeded `md_bars_1m` bars -> `run_cycle` (mock
//! LLM, `AGENT_SUBMIT_ENABLED` armed) -> a REAL registry write. Proves the
//! whole chain from Timescale bars through to a `strategies` row, not just
//! each piece in isolation (`bars.rs`'s own Postgres-gated tests prove
//! `fetch_bars` alone; `promote_registry_it.rs` proves the registry client
//! alone). Mirrors `promote_registry_it.rs`'s pool/cleanup/spawn_registry
//! pattern exactly, extended with a seeded `md_bars_1m` table.
//!
//! Run with:
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:5432/trading \
//!   cargo test -p agent-runner --test factory_schedule_it -- --ignored`

use std::time::Duration;

use agent_runner::factory::{run_cycle, FactoryDeps, FactoryScheduleConfig, ScheduledBrief};
use agent_runner::promote::{HttpRegistryClient, PromoteConfig};
use agent_runner::prompts::PromptStore;
use core_api::strategy_registry::{router, StrategyRegistryState};
use llm::{MockProvider, NoopSleeper, Router, RouterConfig, Tier, TierPrice};
use rust_decimal::Decimal;
use sqlx::postgres::PgPoolOptions;
use sqlx::types::chrono::{DateTime, Utc};

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    core_api::oms::db::run_migrations(&pool).await.unwrap();
    ensure_md_bars_1m_table(&pool).await;
    pool
}

/// `CREATE TABLE IF NOT EXISTS` is NOT safe against concurrent callers in
/// Postgres — two sessions can both pass the existence check before either
/// commits, and the loser gets a duplicate-key error on `pg_type`
/// (SQLSTATE `23505`) instead of a clean no-op. This file's tests run
/// alongside `factory::bars::postgres_tests` (which creates this same
/// table) under `cargo test -p agent-runner -- --ignored`, so swallow
/// exactly that race outcome.
async fn ensure_md_bars_1m_table(pool: &sqlx::PgPool) {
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

/// Per-id/per-instrument cleanup, NOT a table-wide `TRUNCATE` — see
/// `promote_registry_it.rs`'s own doc comment on why (a shared `TRUNCATE`
/// races with other concurrently-running `#[ignore]`d tests in this
/// crate). Child table first for the FK.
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
    sqlx::query("DELETE FROM md_bars_1m WHERE instrument_id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
}

fn to_timestamptz(ts_ns: i64) -> DateTime<Utc> {
    let secs = ts_ns.div_euclid(1_000_000_000);
    let nsecs = ts_ns.rem_euclid(1_000_000_000) as u32;
    DateTime::<Utc>::from_timestamp(secs, nsecs).unwrap()
}

async fn seed_bar(pool: &sqlx::PgPool, instrument_id: &str, ts_open_ns: i64, price: &str) {
    let p: Decimal = price.parse().unwrap();
    sqlx::query(
        "INSERT INTO md_bars_1m (ts_open, instrument_id, span, source, ts_open_ns, open, high, low, close, volume, trade_count) \
         VALUES ($1, $2, '1m', 0, $3, $4, $4, $4, $4, 0, 1) \
         ON CONFLICT (ts_open, instrument_id, span, source) DO NOTHING",
    )
    .bind(to_timestamptz(ts_open_ns))
    .bind(instrument_id)
    .bind(ts_open_ns)
    .bind(p)
    .execute(pool)
    .await
    .unwrap();
}

/// Spawn the strategy registry behind core-api's REAL auth layer.
///
/// Mounting the bare router was the whole of `F-12`. Without `require_auth`
/// nothing injects an `AuthedUser`, so the registry's write guard correctly
/// answered 403 to every write — and all three of this package's ignored tests
/// failed on it. That looked like two unrelated causes in the backlog and was
/// one.
///
/// Asserting against the 403 would have been the other option and is the wrong
/// one: it would pin a test to the absence of a layer production always has,
/// so the guard's real behaviour — a service token being ACCEPTED — would stay
/// untested forever.
///
/// `BOT_SERVICE_TOKEN` is set per-process here rather than read from the
/// environment, so the suite does not depend on the ambient shell.
/// The service bearer both the harness and its client use.
const TEST_SERVICE_TOKEN: &str = "test-service-token";

async fn spawn_registry(pool: sqlx::PgPool) -> String {
    let app = router(StrategyRegistryState { pool: pool.clone() }).layer(
        axum::middleware::from_fn_with_state(
            core_api::auth::session::AuthMwState {
                pool,
                csrf_exempt_prefixes: std::sync::Arc::new(vec![]),
                bot_service_token: std::sync::Arc::new(Some(TEST_SERVICE_TOKEN.to_string())),
            },
            core_api::auth::session::require_auth,
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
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
  "universe": {{ "asset_class": "us_equity", "symbols": ["AAPL.US"] }},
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

const DAY_NS: i64 = 86_400_000_000_000;

#[tokio::test]
#[ignore]
async fn run_cycle_armed_registers_and_promotes_a_pass_strategy_end_to_end() {
    const ID: &str = "factory-schedule-it-e2e";
    let pool = pool().await;
    cleanup(&pool, ID).await;

    // Same 6-bar SmaCross(2,3) fixture as `pipeline_to_report_it.rs` — one
    // completed, profitable round trip, num_trades = 1.
    let closes = ["12.0", "10.0", "10.0", "12.0", "11.4", "13.0"];
    for (i, price) in closes.iter().enumerate() {
        seed_bar(&pool, ID, i as i64 * DAY_NS, price).await;
    }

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
    let router = Router::new(happy_path_provider(ID), test_router_config(), NoopSleeper);

    let deps = FactoryDeps {
        router,
        prompts: real_prompts(),
        pool: pool.clone(),
        client,
        promote_cfg,
        schedule: vec![ScheduledBrief {
            instrument_id: ID.to_string(),
            objective: "trend continuation on daily bars".to_string(),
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

    // now_ns just past the last seeded bar (5 * DAY_NS); the 30-day
    // lookback comfortably covers all 6 seeded bars (0..5 * DAY_NS).
    let now_ns = 10 * DAY_NS;
    let stats = run_cycle(&deps, now_ns).await;

    // Submission is ARMED here against a real registry, so this counts what
    // the registry decided — not what the factory's advisory pre-gate thought.
    assert_eq!(stats.approved, 1);
    assert_eq!(stats.rejected, 0);
    assert_eq!(stats.dry_run, 0);
    assert_eq!(stats.error, 0);
    assert_eq!(stats.skipped, 0);

    let rows = core_api::strategy_registry::db::get_by_id(&pool, ID)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].status,
        core_api::strategy_registry::db::StrategyStatus::Approved
    );

    cleanup(&pool, ID).await;
}
