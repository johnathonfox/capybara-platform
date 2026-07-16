//! Postgres-gated admin-audit integration. Run with a throwaway postgres:16
//! and `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test admin_db_it -- --ignored`.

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
