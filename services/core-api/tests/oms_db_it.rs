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

async fn origin_of(pool: &PgPool, order_id: &str) -> i16 {
    sqlx::query_scalar("SELECT origin FROM oms_orders WHERE order_id = $1")
        .bind(order_id)
        .fetch_one(pool)
        .await
        .expect("fetch origin")
}

/// Record a submission the way `submit::db::write_ahead` does. `strategy_id`
/// present ⇒ a bot placed it; absent ⇒ the operator did.
async fn record_submission(pool: &PgPool, client_order_id: &str, strategy_id: Option<&str>) {
    sqlx::query(
        "INSERT INTO order_submissions
           (client_order_id, instrument_id, side, request, status, ts_submitted, strategy_id)
         VALUES ($1,'AAPL.US',1,'{}'::jsonb,'pending',0,$2)
         ON CONFLICT (client_order_id) DO UPDATE SET strategy_id = EXCLUDED.strategy_id",
    )
    .bind(client_order_id)
    .bind(strategy_id)
    .execute(pool)
    .await
    .expect("record submission");
}

/// The distinction that did not exist before 2026-08-17: every order was
/// MANUAL. Same fold, same table, three different answers — decided by what
/// our own submission record says rather than by anything the broker sends.
#[tokio::test]
#[ignore = "requires OMS_TEST_URL to a running Postgres"]
async fn origin_separates_bot_from_operator_from_external() {
    let bot_id = "capy-11111111-1111-4111-8111-111111111111";
    let manual_id = "capy-22222222-2222-4222-8222-222222222222";
    let foreign_id = "33333333-3333-4333-8333-333333333333";

    let pool = setup(bot_id).await;
    for id in [manual_id, foreign_id] {
        sqlx::query("DELETE FROM oms_order_events WHERE order_id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .expect("cleanup events");
        sqlx::query("DELETE FROM oms_orders WHERE order_id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .expect("cleanup orders");
    }

    record_submission(&pool, bot_id, Some("soxl-long-only")).await;
    record_submission(&pool, manual_id, None).await;
    // Nothing recorded for `foreign_id` — that absence IS the signal.

    for (id, ts) in [(bot_id, 10), (manual_id, 20), (foreign_id, 30)] {
        let out = process(&pool, &update(id, "new", ts))
            .await
            .expect("process");
        assert!(matches!(out, Processed::Emit(_)), "{id} should emit");
    }

    assert_eq!(origin_of(&pool, bot_id).await, 2, "a bot's order is BOT");
    assert_eq!(
        origin_of(&pool, manual_id).await,
        1,
        "the operator's is MANUAL"
    );
    assert_eq!(
        origin_of(&pool, foreign_id).await,
        3,
        "an order we hold no record of submitting is EXTERNAL"
    );
}

/// The emitted event must carry the strategy, not just the row — the proto
/// defines `strategy_id` as "set when origin = BOT", and downstream P&L
/// attribution reads the event.
#[tokio::test]
#[ignore = "requires OMS_TEST_URL to a running Postgres"]
async fn a_bot_order_emits_its_strategy_id() {
    let order_id = "capy-44444444-4444-4444-8444-444444444444";
    let pool = setup(order_id).await;
    record_submission(&pool, order_id, Some("btc-1h-zscore-mean-reversion-tight")).await;

    let out = process(&pool, &update(order_id, "new", 40))
        .await
        .expect("process");
    let Processed::Emit(event) = out else {
        panic!("expected an emit")
    };
    assert_eq!(event.origin, 2);
    assert_eq!(event.strategy_id, "btc-1h-zscore-mean-reversion-tight");
}

/// A protective leg has NO submission row of its own — the entry's row carries
/// `protective_order_id` — so a lookup on the leg's own id finds nothing. It
/// must resolve to the entry it guards, or the order protecting a bot's
/// position gets filed as a stranger's.
#[tokio::test]
#[ignore = "requires OMS_TEST_URL to a running Postgres"]
async fn a_protective_leg_inherits_the_entry_it_guards() {
    let entry = "capy-55555555-5555-4555-8555-555555555555";
    let leg = "capy-55555555-5555-4555-8555-555555555555-prot-1";

    let pool = setup(entry).await;
    sqlx::query("DELETE FROM oms_order_events WHERE order_id = $1")
        .bind(leg)
        .execute(&pool)
        .await
        .expect("cleanup events");
    sqlx::query("DELETE FROM oms_orders WHERE order_id = $1")
        .bind(leg)
        .execute(&pool)
        .await
        .expect("cleanup orders");

    // Only the ENTRY is recorded, exactly as the submit path leaves it.
    record_submission(&pool, entry, Some("soxl-long-only")).await;

    let out = process(&pool, &update(leg, "new", 50))
        .await
        .expect("process");
    let Processed::Emit(event) = out else {
        panic!("expected an emit")
    };
    assert_eq!(
        origin_of(&pool, leg).await,
        2,
        "the guard of a bot's position is the bot's"
    );
    assert_eq!(event.strategy_id, "soxl-long-only");
}
