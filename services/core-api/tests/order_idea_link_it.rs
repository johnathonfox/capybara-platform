//! PLAN B8: an order records the trade idea it was loaded from, and the idea
//! moves to `submitted` once the broker takes the order. Metadata only:
//! nothing here can change what is sent or whether it is allowed.
//!
//! Postgres-gated like the other `*_it.rs` (`SUBMIT_TEST_URL`).

use core_api::risk::request::OrderRequest;
use sqlx::postgres::PgPoolOptions;
use sqlx::Row;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    pool
}

fn unique(prefix: &str) -> String {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}{n:032x}")
        .chars()
        .take(prefix.len() + 32)
        .collect()
}

/// A symbol nobody else's open idea holds (one open idea per symbol).
fn unique_symbol() -> String {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    (0..6)
        .map(|i| (b'A' + ((n >> (5 * i)) % 26) as u8) as char)
        .collect()
}

async fn insert_idea(pool: &sqlx::PgPool, status: &str) -> String {
    let id = unique("idea_");
    sqlx::query(
        "INSERT INTO trade_ideas (id, symbol, origin, status, expires_at)
         VALUES ($1, $2, 'adhoc', $3, now() + interval '1 hour')",
    )
    .bind(&id)
    .bind(unique_symbol())
    .bind(status)
    .execute(pool)
    .await
    .unwrap();
    id
}

fn order(idea_id: Option<&str>) -> OrderRequest {
    serde_json::from_value(serde_json::json!({
        "instrument_id": "NVDA.US",
        "side": "buy",
        "order_type": "limit",
        "limit_price": "100",
        "qty": "1",
        "time_in_force": "day",
        "idea_id": idea_id,
    }))
    .unwrap()
}

#[tokio::test]
#[ignore = "requires SUBMIT_TEST_URL"]
async fn the_write_ahead_row_records_the_idea_id() {
    let pool = pool().await;
    let idea = insert_idea(&pool, "loaded").await;
    let coid = unique("capy-it-");
    let req = order(Some(&idea));
    core_api::submit::db::write_ahead(&pool, &coid, &req, None, None)
        .await
        .unwrap();
    let row =
        sqlx::query("SELECT idea_id, request FROM order_submissions WHERE client_order_id = $1")
            .bind(&coid)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        row.get::<Option<String>, _>("idea_id").as_deref(),
        Some(idea.as_str())
    );
    let echo: serde_json::Value = row.get("request");
    assert_eq!(echo["idea_id"], idea.as_str());

    // No link: the column is NULL, nothing else changes.
    let coid2 = unique("capy-it-");
    core_api::submit::db::write_ahead(&pool, &coid2, &order(None), None, None)
        .await
        .unwrap();
    let none: Option<String> =
        sqlx::query_scalar("SELECT idea_id FROM order_submissions WHERE client_order_id = $1")
            .bind(&coid2)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(none, None);
}

#[tokio::test]
#[ignore = "requires SUBMIT_TEST_URL"]
async fn a_loaded_or_analyzed_idea_becomes_submitted_once() {
    let pool = pool().await;
    for from in ["loaded", "analyzed"] {
        let id = insert_idea(&pool, from).await;
        let row = core_api::ideas::db::mark_submitted(&pool, &id)
            .await
            .unwrap();
        assert_eq!(row.status.as_str(), "submitted", "from {from}");
        assert!(row.submitted_at.is_some());
        // A second order from the same idea leaves it as it is.
        assert!(core_api::ideas::db::mark_submitted(&pool, &id)
            .await
            .is_err());
    }
}

#[tokio::test]
#[ignore = "requires SUBMIT_TEST_URL"]
async fn ideas_that_cannot_be_submitted_are_left_alone() {
    let pool = pool().await;
    for from in ["dismissed", "rejected", "pending"] {
        let id = insert_idea(&pool, from).await;
        assert!(
            core_api::ideas::db::mark_submitted(&pool, &id)
                .await
                .is_err(),
            "{from}"
        );
        let status: String = sqlx::query_scalar("SELECT status FROM trade_ideas WHERE id = $1")
            .bind(&id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(status, from);
    }
}

#[test]
fn idea_id_is_wire_metadata_and_defaults_to_none() {
    let req: OrderRequest = serde_json::from_value(serde_json::json!({
        "instrument_id": "NVDA.US", "side": "buy", "order_type": "market",
        "qty": "1", "time_in_force": "day"
    }))
    .unwrap();
    assert_eq!(req.idea_id, None);
    assert_eq!(order(Some("idea_x")).idea_id.as_deref(), Some("idea_x"));
}
