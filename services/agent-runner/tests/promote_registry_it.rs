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
//! `core_api::strategy_registry::router` has NO auth middleware baked in
//! (main.rs wraps it separately at composition time) — this test drives
//! the router directly, so it proves the client/DB-write chain, not
//! bearer-token enforcement (that's core-api's own slice-L test surface).
//!
//! Run with a throwaway postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p agent-runner --test promote_registry_it -- --ignored`.

use agent_runner::promote::client::RegistryClient;
use agent_runner::promote::{HttpRegistryClient, RemoteStatus};
use backtester::BacktestConfig;
use contracts::spec::{
    AnySpec, DataFeed, Entry, EntryRule, Evaluate, Exit, OrderType, Risk, Schedule, Signal, Sizing,
    SpecAssetClass, StrategySpec, Timeframe, Universe, UniverseStatic,
};
use core_api::strategy_registry::{router, StrategyRegistryState};
use promotion::check::GateConfig;
use promotion::claims::StatedMetrics;
use rust_decimal::Decimal;
use sqlx::postgres::PgPoolOptions;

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
            symbols: vec!["AAPL.US".to_string()],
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
