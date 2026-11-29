//! Postgres-gated end-to-end for the brief worker (DECISIONS 22): a queued
//! brief -> `Worker::step` (mock LLM, registry armed) -> core-api's real
//! `/briefs` and `/strategies` routes behind its real auth layer -> a
//! registered version that core-api's own gate judged, and a brief that
//! reads core-api's record.
//!
//! ```text
//! SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//! PGHOST=localhost PGPORT=55432 PGUSER=trading PGPASSWORD=trading \
//! MARKETDATA_DB=marketdata \
//!   cargo test -p agent-runner --test brief_worker_it -- --ignored --test-threads=1
//! ```
//!
//! The brief tables are emptied first: the worker claims the oldest queued
//! brief, and only brief tests write those tables.

use std::time::Duration;

use agent_runner::briefs::client::BriefsClient;
use agent_runner::briefs::recorder::RunRecorder;
use agent_runner::briefs::status::BriefWorkerBoard;
use agent_runner::briefs::worker::{BriefWorkerConfig, Stepped, Worker};
use agent_runner::promote::{HttpRegistryClient, PromoteConfig};
use agent_runner::prompts::PromptStore;
use contracts::brief_ops::{check_new_brief, BriefLimits, NewBrief};
use llm::{BudgetConfig, BudgetedProvider, MockProvider, NoopSleeper, Router, RouterConfig, Tier};
use rust_decimal::Decimal;
use sqlx::postgres::PgPoolOptions;

mod common;

use common::{
    cleanup_bars, marketdata_pool, seed_regular_hours_days, spawn_core_api_with_briefs,
    TEST_SERVICE_TOKEN,
};

/// Not `AAPL.US` or `MSFT.US`: the other suites own those symbols' bars.
const SYMBOL: &str = "SPY.US";
/// No bars are seeded for this one, and no other suite seeds any. (It was
/// SOXS.US until DECISIONS 33 reserved SOXS from the factory.)
const BARE_SYMBOL: &str = "ETH-USD.X";
const OBJECTIVE: &str = "Trend continuation on daily bars: buy a fast/slow cross";
const CLOSES: &[&str] = &[
    "12.0", "10.0", "10.0", "12.0", "11.4", "13.0", "12.0", "10.0", "10.0", "12.0", "11.4", "13.0",
];
const BARS_PER_DAY: usize = 45;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    core_api::oms::db::run_migrations(&pool).await.unwrap();
    let owned = "SELECT strategy_id FROM strategy_briefs";
    for q in [
        "DELETE FROM strategy_brief_runs".to_string(),
        format!("DELETE FROM strategy_promotions WHERE id IN ({owned})"),
        format!("DELETE FROM strategies WHERE id IN ({owned})"),
        "DELETE FROM strategy_briefs".to_string(),
    ] {
        sqlx::query(&q).execute(&pool).await.unwrap();
    }
    pool
}

/// Queue a brief the way `POST /briefs` does; returns (brief id, lineage).
async fn queue(pool: &sqlx::PgPool, instrument: &str) -> (String, String) {
    let registry = contracts::registry::Registry::load_default().unwrap();
    let checked = check_new_brief(
        &registry,
        &NewBrief {
            instrument_id: instrument.into(),
            objective: OBJECTIVE.into(),
            long_only: Some(true),
            strategy_id: None,
        },
        &BriefLimits {
            objective_min_chars: 10,
            objective_max_chars: 1000,
        },
    )
    .unwrap();
    let sid = promotion::lineage::lineage_id(instrument, OBJECTIVE, None);
    let lim = core_api::briefs::db::CreateLimits {
        day_start: chrono::Utc::now() - chrono::Duration::days(1),
        daily_max: 100,
        max_open: 100,
        expires_at: chrono::Utc::now() + chrono::Duration::hours(1),
    };
    // A registry instrument: nothing to follow (DECISIONS 23).
    match core_api::briefs::db::create(pool, &checked, &sid, "derived", "it", &lim, None)
        .await
        .unwrap()
    {
        core_api::briefs::db::Created::New(id) => (id, sid),
        _ => panic!("the brief was not queued"),
    }
}

fn mock(symbol: &str) -> MockProvider {
    let spec = format!(
        r#"{{
  "spec_version": "0.1",
  "id": "whatever-the-model-says",
  "universe": {{ "asset_class": "us_equity", "symbols": ["{symbol}"] }},
  "data": ["bars_1m"],
  "signals": [{{ "id": "fast_slow", "type": "sma_cross", "fast": 2, "slow": 3 }}],
  "entry": {{ "rule": "all_signals", "order_type": "market" }},
  "exit": {{ "stop_loss_pct": 4.0, "take_profit_pct": 6.0 }},
  "sizing": {{ "method": "fixed_fraction", "position_pct": 25.0 }},
  "risk": {{ "max_positions": 5, "max_gross_exposure": 1.25, "daily_loss_kill_pct": 5.0, "max_drawdown_kill_pct": 25.0 }},
  "schedule": {{ "evaluate": "on_bar_close", "timeframe": "1d" }}
}}"#
    );
    MockProvider::default()
        .with_fixture(
            "analyst",
            Tier::Cheap,
            r#"{"thesis": "trend continuation", "key_levels": ["11"], "confidence": 0.6}"#,
        )
        .with_fixture("debate_bull", Tier::Cheap, r#"{"argument": "momentum"}"#)
        .with_fixture("debate_bear", Tier::Cheap, r#"{"argument": "reversal"}"#)
        .with_fixture("debate_judge", Tier::Cheap, r#"{"synthesis": "long bias"}"#)
        .with_fixture(
            "architect",
            Tier::Frontier,
            format!(r#"{{"spec": {spec}, "stated_metrics": {{"risk_reward": "1.5"}}}}"#),
        )
        .with_fixture("risk_critic", Tier::Frontier, r#"{"verdict": "approve"}"#)
}

async fn worker(
    base: &str,
    md: sqlx::PgPool,
    symbol: &str,
) -> Worker<MockProvider, NoopSleeper, HttpRegistryClient> {
    let router_cfg = RouterConfig::from_env_scoped("BRIEF_WORKER_IT_UNSET_");
    let mut budget = BudgetConfig::from_router(&router_cfg, Decimal::TWO);
    budget.allow_zero_prices = true;
    Worker {
        cfg: BriefWorkerConfig {
            core_api_url: base.into(),
            service_token: TEST_SERVICE_TOKEN.into(),
            poll: Duration::from_secs(1),
            heartbeat: Duration::from_secs(60),
            run_cap_usd: Decimal::TWO,
            stale_after: Duration::from_secs(60),
            span: "1m".into(),
            source: None,
            // core-api's gate default when PROMOTION_BACKTEST_LOOKBACK_NS is
            // unset, as it is here.
            lookback: Duration::from_secs(30 * 86_400),
            min_bars: 500,
            report_retry_for: Duration::from_secs(5),
        },
        router: Router::new(
            BudgetedProvider::new(RunRecorder::new(mock(symbol)), budget).unwrap(),
            router_cfg,
            NoopSleeper,
        ),
        prompts: PromptStore::load(concat!(env!("CARGO_MANIFEST_DIR"), "/prompts")),
        briefs: BriefsClient::new(base, TEST_SERVICE_TOKEN, Duration::from_secs(30)).unwrap(),
        registry: HttpRegistryClient::new(base.into(), TEST_SERVICE_TOKEN.into()),
        promote_cfg: PromoteConfig::resolve(
            true,
            Some(TEST_SERVICE_TOKEN.into()),
            Some(base.into()),
            None,
            None,
            None,
            None,
        )
        .unwrap(),
        pool: md,
    }
}

#[tokio::test]
#[ignore]
async fn a_brief_is_authored_registered_and_judged_by_core_api() {
    let pool = pool().await;
    let md = marketdata_pool().await;
    cleanup_bars(&md, SYMBOL).await;
    seed_regular_hours_days(&md, SYMBOL, CLOSES, BARS_PER_DAY).await;
    let (id, sid) = queue(&pool, SYMBOL).await;

    let base = spawn_core_api_with_briefs(pool.clone()).await;
    let w = worker(&base, md, SYMBOL).await;
    let board = BriefWorkerBoard::starting(0, 1, 60, &Decimal::TWO);
    assert_eq!(w.step(&board).await.unwrap(), Stepped::Reported);

    // core-api's own record: the version its gate judged, under the
    // brief's lineage, and the brief closed on it.
    let b = core_api::briefs::db::get(&pool, &id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(b.status, "done", "{b:?}");
    let runs = core_api::briefs::db::runs_of(&pool, &id, true)
        .await
        .unwrap();
    assert_eq!(runs.len(), 1);
    let r = &runs[0];
    assert_eq!(
        (r.strategy_id.as_deref(), r.strategy_version),
        (Some(sid.as_str()), Some(1))
    );
    assert_eq!(r.outcome.as_deref(), Some("approved"), "{r:?}");
    assert_eq!(r.runner_verdict.as_deref(), Some("pass"));
    assert_eq!(r.brief_check, None, "a long spec on a long-only brief");
    let turns = r.transcript.as_ref().unwrap().as_array().unwrap();
    let roles: Vec<&str> = turns.iter().filter_map(|t| t["role"].as_str()).collect();
    assert!(
        roles.contains(&"architect") && roles.contains(&"risk_critic"),
        "{roles:?}"
    );
    assert!(turns.iter().all(|t| t["model"].is_string()));
    assert!(!r.models.as_ref().unwrap().as_array().unwrap().is_empty());
    let verdict = core_api::briefs::db::registry_outcome(&pool, &sid, 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(verdict.verdict.as_deref(), Some("Pass"));
    assert!(!verdict.active, "activation stays an admin's step");

    let report = board.snapshot(::common::time::now_unix_ns());
    assert_eq!((report.runs_reported, report.runs_failed), (1, 0));
    assert_eq!(w.step(&board).await.unwrap(), Stepped::Idle);
}

#[tokio::test]
#[ignore]
async fn a_brief_without_history_fails_before_any_spend() {
    let pool = pool().await;
    let md = marketdata_pool().await;
    cleanup_bars(&md, BARE_SYMBOL).await;
    let (id, sid) = queue(&pool, BARE_SYMBOL).await;

    let base = spawn_core_api_with_briefs(pool.clone()).await;
    let w = worker(&base, md, BARE_SYMBOL).await;
    let board = BriefWorkerBoard::starting(0, 1, 60, &Decimal::TWO);
    assert_eq!(w.step(&board).await.unwrap(), Stepped::Failed);
    assert_eq!(
        w.router.provider().snapshot().calls,
        0,
        "no model was called"
    );

    let b = core_api::briefs::db::get(&pool, &id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (b.status.as_str(), b.status_reason.as_deref()),
        ("failed", Some("failed"))
    );
    let r = &core_api::briefs::db::runs_of(&pool, &id, true)
        .await
        .unwrap()[0];
    assert_eq!(r.error_class.as_deref(), Some("insufficient_history"));
    assert_eq!(r.cost_usd, Decimal::ZERO);
    assert!(core_api::briefs::db::registry_outcome(&pool, &sid, 1)
        .await
        .unwrap()
        .is_none());
}
