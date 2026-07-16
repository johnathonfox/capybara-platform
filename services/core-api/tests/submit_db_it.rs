//! Postgres-gated submission-ledger tests. Run with a throwaway postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test submit_db_it -- --ignored`.

use core_api::risk::request::OrderRequest;
use core_api::submit::db;
use sqlx::postgres::PgPoolOptions;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    sqlx::query("TRUNCATE order_submissions, order_rejections, oms_orders")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

fn req() -> OrderRequest {
    OrderRequest {
        instrument_id: "AAPL.US".into(),
        side: "buy".into(),
        order_type: "market".into(),
        qty: Some("10".into()),
        time_in_force: "day".into(),
        ..Default::default()
    }
}

#[tokio::test]
#[ignore]
async fn write_ahead_dedups_a_duplicate_client_order_id() {
    let pool = pool().await;
    let first = db::write_ahead(&pool, "capy-x", &req()).await.unwrap();
    assert!(matches!(first, db::WriteAhead::Inserted));
    let second = db::write_ahead(&pool, "capy-x", &req()).await.unwrap();
    assert!(matches!(second, db::WriteAhead::Duplicate(_)));
}

#[tokio::test]
#[ignore]
async fn record_rejection_persists_codes() {
    let pool = pool().await;
    let msgs = serde_json::json!(["too big"]);
    db::record_rejection(&pool, "capy-r", &req(), &["exceeds_qty"], &msgs, 7)
        .await
        .unwrap();
    let n: i64 =
        sqlx::query_scalar("SELECT count(*) FROM order_rejections WHERE client_order_id='capy-r'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
#[ignore]
async fn net_position_sums_filled_buys_minus_sells() {
    use rust_decimal::Decimal;
    use std::str::FromStr;
    let pool = pool().await;
    // Two filled orders on AAPL: buy 10, sell 4 → net 6.
    for (oid, side, filled) in [("o1", 1i16, "10"), ("o2", 2i16, "4")] {
        sqlx::query(
            "INSERT INTO oms_orders (order_id, broker_order_id, instrument_id, side, status, origin, qty, filled_qty, ts_ns)
             VALUES ($1,'b','AAPL.US',$2,4,1,'10',$3::numeric,0)")
            .bind(oid).bind(side).bind(filled).execute(&pool).await.unwrap();
    }
    let net = db::net_position(&pool, "AAPL.US").await.unwrap();
    assert_eq!(net, Decimal::from_str("6").unwrap());
}

#[tokio::test]
#[ignore]
async fn pending_submissions_returns_only_pending_rows() {
    let pool = pool().await;
    db::write_ahead(&pool, "capy-pending", &req())
        .await
        .unwrap();
    db::write_ahead(&pool, "capy-done", &req()).await.unwrap();
    db::mark_submitted(&pool, "capy-done", "b-1", 200)
        .await
        .unwrap();
    let rows = db::pending_submissions(&pool).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].client_order_id, "capy-pending");
    assert!(rows[0].ts_submitted > 0);
}
