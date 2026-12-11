//! Postgres-gated reconcile integration: proves E's synthetics project through
//! B and pending rows resolve. Run with a throwaway postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test reconcile_it -- --ignored --test-threads=1`.
//!
//! **`--test-threads=1` is required, not optional** — `pool()` TRUNCATEs shared
//! tables, so parallel runs have each test wiping rows the others are asserting
//! on, and the failures look exactly like a real regression. See
//! `submit_db_it.rs`'s header.

use std::collections::HashSet;

use contracts::registry::Registry;
use core_api::oms::db::{process, Processed};
use core_api::reconcile::convert::rest_order_to_update;
use core_api::reconcile::pending::{resolve_pending, PendingResolution};
use core_api::risk::request::OrderRequest;
use core_api::submit::db as sdb;
use sqlx::postgres::PgPoolOptions;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    // `position_adjustments` is in this list because `net_position` (asserted
    // below) now sums it alongside `oms_orders` (B5-BL9).
    sqlx::query(
        "TRUNCATE order_submissions, order_rejections, oms_orders, oms_order_events, position_adjustments",
    )
        .execute(&pool)
        .await
        .unwrap();
    pool
}

#[tokio::test]
#[ignore]
async fn reconcile_synthetic_projects_a_lost_fill_into_oms_orders() {
    let pool = pool().await;
    let registry = Registry::load_default().unwrap();

    // A filled crypto order the stream "lost" (no oms_orders row yet).
    //
    // Carries the fields a REAL Alpaca order carries, not the minimum this
    // test used to need: `asset_id`, `asset_class`, `time_in_force` and
    // `extended_hours` are all present on every order the broker returns, and
    // the SDK's `Order` requires them. The old fixture omitted them and passed
    // only because the hand-rolled struct defaulted everything — the comment
    // above it already claimed "real-shaped", which it was not.
    let raw = r#"{"id":"b-1","client_order_id":"capy-lost","symbol":"BTCUSD",
        "asset_id":"276e2673-764b-4ab6-a611-caf665ca6340","asset_class":"crypto",
        "time_in_force":"gtc","extended_hours":false,
        "side":"buy","order_type":"market","order_class":"simple",
        "qty":"0.001","filled_qty":"0.001","filled_avg_price":"64000",
        "status":"filled","updated_at":"2026-07-15T10:00:00Z"}"#;
    let update = rest_order_to_update(raw, &registry, 1).unwrap().unwrap();

    // Project via B's real path.
    let out = process(&pool, &update).await.unwrap();
    assert!(
        matches!(out, Processed::Emit(_)),
        "first reconcile should emit"
    );

    // Re-processing the identical synthetic dedups (content-addressed key).
    let dup = process(&pool, &update).await.unwrap();
    assert!(matches!(dup, Processed::Duplicate), "second should dedup");

    // oms_orders now reflects the fill.
    let net = sdb::net_position(&pool, "BTC-USD.X").await.unwrap();
    assert_eq!(net.to_string(), "0.001");
}

fn req() -> OrderRequest {
    OrderRequest {
        instrument_id: "BTC-USD.X".into(),
        side: "buy".into(),
        order_type: "market".into(),
        qty: Some("0.001".into()),
        time_in_force: "gtc".into(),
        ..Default::default()
    }
}

#[tokio::test]
#[ignore]
async fn pending_sweep_marks_present_submitted_and_absent_failed() {
    let pool = pool().await;

    // Two pending rows: one present at broker, one not.
    sdb::write_ahead(&pool, "capy-present", &req(), None, None)
        .await
        .unwrap();
    sdb::write_ahead(&pool, "capy-absent", &req(), None, None)
        .await
        .unwrap();

    let present: HashSet<String> = ["capy-present".to_string()].into_iter().collect();
    let rows = sdb::pending_submissions(&pool).await.unwrap();
    assert_eq!(rows.len(), 2);

    // grace 0, now large → absent resolves Failed immediately.
    for row in rows {
        match resolve_pending(
            &row.client_order_id,
            row.ts_submitted,
            &present,
            true,
            0,
            i64::MAX,
        ) {
            PendingResolution::Submitted => {
                sdb::mark_submitted(&pool, &row.client_order_id, "b-present", 200)
                    .await
                    .unwrap();
            }
            PendingResolution::Failed => {
                sdb::mark_status(&pool, &row.client_order_id, "failed", 0)
                    .await
                    .unwrap();
            }
            PendingResolution::Leave => {}
            // The page was passed as complete, so this cannot arise here.
            PendingResolution::Unconfirmed => unreachable!("complete page"),
        }
    }

    let present_status: String = sqlx::query_scalar(
        "SELECT status FROM order_submissions WHERE client_order_id='capy-present'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let absent_status: String = sqlx::query_scalar(
        "SELECT status FROM order_submissions WHERE client_order_id='capy-absent'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(present_status, "submitted");
    assert_eq!(absent_status, "failed");
}
