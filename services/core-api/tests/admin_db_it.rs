//! Postgres-gated admin-audit integration. Run with a throwaway postgres:16
//! and `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test admin_db_it -- --ignored --test-threads=1`
//! (every test TRUNCATEs `admin_actions`).

use core_api::admin::db;
use sqlx::postgres::PgPoolOptions;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    sqlx::query("TRUNCATE admin_actions")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

#[tokio::test]
#[ignore]
async fn record_admin_action_round_trips_the_jsonb_summary() {
    let pool = pool().await;
    let summary = serde_json::json!({
        "canceled": [{"broker_order_id": "o1", "status": "canceled"}],
        "flattened": [],
        "errors": []
    });
    db::record_admin_action(&pool, "cancel_all", "admin", &summary, 42)
        .await
        .unwrap();

    let row: (String, String, serde_json::Value, i64) = sqlx::query_as(
        "SELECT action, username, result, ts_ns FROM admin_actions WHERE username='admin'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.0, "cancel_all");
    assert_eq!(row.1, "admin");
    assert_eq!(row.2, summary);
    assert_eq!(row.3, 42);
}

/// Gap #82: newest first, capped, counted, and `result` verbatim, including
/// a panic's start marker and a JSON null.
#[tokio::test]
#[ignore]
async fn list_admin_actions_is_newest_first_capped_and_verbatim() {
    let pool = pool().await;
    let started = serde_json::json!({"status": "started"});
    db::record_admin_action(&pool, "panic_started", "admin", &started, 1)
        .await
        .unwrap();
    db::record_admin_action(&pool, "panic", "admin", &serde_json::Value::Null, 2)
        .await
        .unwrap();
    let summary = serde_json::json!({"canceled": [], "flattened": [{"instrument_id": "BTC-USD.X", "qty": "0.00010000", "status": "accepted", "broker_order_id": null}], "errors": [], "unprotected": []});
    db::record_admin_action(
        &pool,
        "flatten_all",
        "it-service (caller: mcp-server)",
        &summary,
        3,
    )
    .await
    .unwrap();

    let (rows, total) = db::list_admin_actions(&pool, 2).await.unwrap();
    assert_eq!(total, 3);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].action, "flatten_all");
    assert_eq!(rows[0].result, summary, "verbatim, decimal strings kept");
    assert_eq!(rows[1].action, "panic");
    assert_eq!(rows[1].result, serde_json::Value::Null);
    assert!(rows[0].id > rows[1].id);
    let (rows, _) = db::list_admin_actions(&pool, 10).await.unwrap();
    assert_eq!(rows[2].result, started);
}
