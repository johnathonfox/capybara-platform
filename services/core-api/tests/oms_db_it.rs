//! Integration tests for the OMS Postgres shell (`oms::db::process`) — the
//! highest-risk code in slice B (transactional dedup, advisory lock, FOR UPDATE
//! load, upsert). Ignored by default so plain `cargo test` needs no database;
//! run with a Postgres up and `OMS_TEST_URL` pointing at it, e.g.
//!
//!   docker run -d --name oms-pg -p 5433:5432 \
//!     -e POSTGRES_USER=trading -e POSTGRES_PASSWORD=trading -e POSTGRES_DB=trading postgres:16
//!   OMS_TEST_URL=postgres://trading:trading@localhost:5433/trading \
//!     cargo test -p core-api --test oms_db_it -- --ignored

use contracts::proto::broker::BrokerOrderUpdate;
use contracts::proto::orders::Status;
use core_api::oms::db::{process, run_migrations, Processed};
use sqlx::PgPool;

/// A broker update for a given order/event, with the identity fields the fold
/// needs. `idempotency_key` is distinct per event (matching slice A's scheme).
fn update(order_id: &str, event: &str, ts: i64) -> BrokerOrderUpdate {
    BrokerOrderUpdate {
        event: event.to_string(),
        idempotency_key: format!("stream:{order_id}:{event}:{ts}"),
        client_order_id: order_id.to_string(),
        broker_order_id: format!("brk-{order_id}"),
        instrument_id: "AAPL.US".to_string(),
        side: "buy".to_string(),
        qty: "10".to_string(),
        ts_event_ns: ts,
        ..Default::default()
    }
}

async fn setup(order_id: &str) -> PgPool {
    let url = std::env::var("OMS_TEST_URL").expect("OMS_TEST_URL");
    let pool = PgPool::connect(&url).await.expect("connect");
    run_migrations(&pool).await.expect("migrate");
    // Isolate this test's rows so reruns are clean.
    sqlx::query("DELETE FROM oms_order_events WHERE order_id = $1")
        .bind(order_id)
        .execute(&pool)
        .await
        .expect("cleanup events");
    sqlx::query("DELETE FROM oms_orders WHERE order_id = $1")
        .bind(order_id)
        .execute(&pool)
        .await
        .expect("cleanup orders");
    pool
}

async fn status_of(pool: &PgPool, order_id: &str) -> i16 {
    sqlx::query_scalar("SELECT status FROM oms_orders WHERE order_id = $1")
        .bind(order_id)
        .fetch_one(pool)
        .await
        .expect("fetch status")
}

async fn ledger_count(pool: &PgPool, order_id: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM oms_order_events WHERE order_id = $1")
        .bind(order_id)
        .fetch_one(pool)
        .await
        .expect("count ledger")
}

#[tokio::test]
#[ignore = "requires OMS_TEST_URL to a running Postgres"]
async fn lifecycle_projects_and_emits() {
    let order_id = "it-lifecycle";
    let pool = setup(order_id).await;

    let mut fill = update(order_id, "fill", 3);
    fill.filled_qty = "10".to_string();
    fill.filled_avg_price = "140.50".to_string();

    assert!(matches!(
        process(&pool, &update(order_id, "pending_new", 1))
            .await
            .unwrap(),
        Processed::Emit(_)
    ));
    assert!(matches!(
        process(&pool, &update(order_id, "new", 2)).await.unwrap(),
        Processed::Emit(_)
    ));
    assert!(matches!(
        process(&pool, &fill).await.unwrap(),
        Processed::Emit(_)
    ));

    assert_eq!(status_of(&pool, order_id).await, Status::Filled as i16);
    assert_eq!(ledger_count(&pool, order_id).await, 3);

    let (filled_qty, avg): (rust_decimal::Decimal, Option<rust_decimal::Decimal>) =
        sqlx::query_as("SELECT filled_qty, avg_fill_px FROM oms_orders WHERE order_id = $1")
            .bind(order_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(filled_qty.to_string(), "10");
    assert_eq!(avg.unwrap().to_string(), "140.50");
}

#[tokio::test]
#[ignore = "requires OMS_TEST_URL to a running Postgres"]
async fn redelivery_is_deduped() {
    let order_id = "it-dedup";
    let pool = setup(order_id).await;

    let ev = update(order_id, "new", 1);
    assert!(matches!(
        process(&pool, &ev).await.unwrap(),
        Processed::Emit(_)
    ));
    // Same idempotency key again ⇒ Duplicate, ledger unchanged.
    assert!(matches!(
        process(&pool, &ev).await.unwrap(),
        Processed::Duplicate
    ));
    assert_eq!(ledger_count(&pool, order_id).await, 1);
}

#[tokio::test]
#[ignore = "requires OMS_TEST_URL to a running Postgres"]
async fn out_of_order_frame_does_not_regress_through_the_db() {
    let order_id = "it-noregress";
    let pool = setup(order_id).await;

    let mut fill = update(order_id, "fill", 2);
    fill.filled_qty = "10".to_string();
    process(&pool, &update(order_id, "new", 1)).await.unwrap();
    process(&pool, &fill).await.unwrap();
    assert_eq!(status_of(&pool, order_id).await, Status::Filled as i16);

    // A late `new` (distinct key) after the fill: recorded in the ledger, but the
    // monotonic guard keeps the projection FILLED — no emit, no regression.
    let late = update(order_id, "new", 3);
    assert!(matches!(
        process(&pool, &late).await.unwrap(),
        Processed::NoChange
    ));
    assert_eq!(status_of(&pool, order_id).await, Status::Filled as i16);
}
