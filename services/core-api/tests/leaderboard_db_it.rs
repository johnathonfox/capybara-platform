//! Postgres-gated `GET /leaderboard` aggregation test. Run with a throwaway
//! postgres:16 and `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test leaderboard_db_it -- --ignored`.
//!
//! Exercises `leaderboard::fetch_metrics` directly against a live pool
//! (mirrors `orders_db_it.rs`/`strategy_registry_db_it.rs`'s pool-only DB-IT
//! convention) rather than the axum handler, which needs only a `PgPool` and
//! carries no broker/registry dependency.

use core_api::leaderboard::fetch_metrics;
use sqlx::postgres::PgPoolOptions;

/// Like `strategy_registry_db_it.rs`'s `pool_no_truncate`: `SUBMIT_TEST_URL`
/// points at the shared local `capybara-pg` container, not a disposable
/// per-run Postgres, so this test must not wipe rows other tests or manual
/// runs left behind. It uses a unique strategy id and deletes only its own
/// rows.
async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    pool
}

/// A strategy id that can't collide with another test or a manual run:
/// `prefix` + current nanosecond timestamp.
fn unique_id(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}-{nanos}")
}

async fn cleanup(pool: &sqlx::PgPool, id: &str, order_ids: &[&str]) {
    for oid in order_ids {
        sqlx::query("DELETE FROM oms_orders WHERE order_id = $1")
            .bind(oid)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM order_submissions WHERE client_order_id = $1")
            .bind(oid)
            .execute(pool)
            .await
            .unwrap();
    }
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

/// Seeds one strategy + one promotion report (a real `BacktestSummary` JSON
/// shape) + two filled `oms_orders` (a sell and a buy) whose
/// `order_submissions.strategy_id` both point at the strategy. Asserts the
/// entry_cash_flow sign/magnitude (`+P*Q` for the sell, `-P2*Q2` for the
/// buy — this tests the SQL aggregate's arithmetic, which is unchanged;
/// only the Rust field name changed from `net_cash_flow`) and that the
/// backtest metrics parsed off the promotion report.
#[tokio::test]
#[ignore]
async fn fetch_metrics_aggregates_cash_flow_and_parses_latest_backtest() {
    let pool = pool().await;
    let id = unique_id("it-leaderboard");
    let sell_id = format!("{id}-sell");
    let buy_id = format!("{id}-buy");

    sqlx::query("INSERT INTO strategies (id, version, spec, status) VALUES ($1, 1, $2, 0)")
        .bind(&id)
        .bind(serde_json::json!({"spec_version": "0.1", "id": id}))
        .execute(&pool)
        .await
        .unwrap();

    let report = serde_json::json!({
        "spec_id": id,
        "version": 1,
        "backtest": {"sharpe": "1.5", "max_drawdown_pct": "12.5", "total_return_pct": "30", "num_trades": 7},
        "verdict": "Pass",
    });
    sqlx::query(
        "INSERT INTO strategy_promotions (id, version, report, verdict) VALUES ($1, 1, $2, 0)",
    )
    .bind(&id)
    .bind(&report)
    .execute(&pool)
    .await
    .unwrap();

    // order_submissions carries the strategy_id attribution (Task 1/2); the
    // client_order_id is the join key to oms_orders.order_id.
    for oid in [&sell_id, &buy_id] {
        sqlx::query(
            "INSERT INTO order_submissions
                (client_order_id, instrument_id, side, request, status, ts_submitted, strategy_id)
             VALUES ($1, 'BTC-USD.X', 1, '{}'::jsonb, 'submitted', 0, $2)",
        )
        .bind(oid)
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
    }

    // A sell of qty 1 @ 100 (+100 cash in) and a buy of qty 2 @ 30 (-60 cash
    // out) -> entry_cash_flow = 100 - 60 = 40. side: 1=Buy, 2=Sell (contracts
    // proto ordering); status: 4=Filled (matches orders_db_it.rs's fixtures).
    sqlx::query(
        "INSERT INTO oms_orders
            (order_id, broker_order_id, instrument_id, side, status, origin,
             qty, filled_qty, avg_fill_px, ts_ns)
         VALUES ($1, 'b-sell', 'BTC-USD.X', 2, 4, 1, '1'::numeric, '1'::numeric, '100'::numeric, 1)",
    )
    .bind(&sell_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO oms_orders
            (order_id, broker_order_id, instrument_id, side, status, origin,
             qty, filled_qty, avg_fill_px, ts_ns)
         VALUES ($1, 'b-buy', 'BTC-USD.X', 1, 4, 1, '2'::numeric, '2'::numeric, '30'::numeric, 2)",
    )
    .bind(&buy_id)
    .execute(&pool)
    .await
    .unwrap();

    let metrics = fetch_metrics(&pool).await.unwrap();
    let m = metrics
        .iter()
        .find(|m| m.id == id)
        .expect("seeded strategy present in fetch_metrics output");

    assert_eq!(m.entry_cash_flow, "40".parse().unwrap());
    assert_eq!(m.sharpe, Some("1.5".parse().unwrap()));
    assert_eq!(m.total_return_pct, Some("30".parse().unwrap()));
    assert_eq!(m.max_drawdown_pct, Some("12.5".parse().unwrap()));
    assert_eq!(m.num_trades, Some(7));

    cleanup(&pool, &id, &[&sell_id, &buy_id]).await;
}

/// A registry strategy with no promotion report is still listed, just
/// unranked (`sharpe: None` etc.), and with no fills its entry_cash_flow is
/// 0 — never dropped from the cohort.
#[tokio::test]
#[ignore]
async fn fetch_metrics_lists_unpromoted_strategy_with_zero_cash_flow() {
    let pool = pool().await;
    let id = unique_id("it-leaderboard-unpromoted");

    sqlx::query("INSERT INTO strategies (id, version, spec, status) VALUES ($1, 1, $2, 0)")
        .bind(&id)
        .bind(serde_json::json!({"spec_version": "0.1", "id": id}))
        .execute(&pool)
        .await
        .unwrap();

    let metrics = fetch_metrics(&pool).await.unwrap();
    let m = metrics
        .iter()
        .find(|m| m.id == id)
        .expect("seeded strategy present in fetch_metrics output");

    assert_eq!(m.sharpe, None);
    assert_eq!(m.total_return_pct, None);
    assert_eq!(m.max_drawdown_pct, None);
    assert_eq!(m.num_trades, None);
    assert_eq!(m.entry_cash_flow, "0".parse().unwrap());

    cleanup(&pool, &id, &[]).await;
}
