//! Postgres-gated `GET /orders` read-side tests. Run with a throwaway
//! postgres:16 and `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test orders_db_it -- --ignored`.
//!
//! Exercises `submit::orders::fetch_orders` directly against a live pool
//! rather than the axum `list_orders` handler — mirrors `submit_db_it.rs` and
//! `reconcile_it.rs`, which test pool-only functions rather than standing up
//! a full `SubmitState` (which would otherwise require a live `TradingClient`
//! / Kafka `Producer` / `Registry` just to reach a DB-backed handler).

use core_api::submit::orders::fetch_orders;
use sqlx::postgres::PgPoolOptions;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    // `position_adjustments` is in this list because `net_position(s)` now sums
    // it alongside `oms_orders` (B5-BL9), so a stray row from another test file
    // would otherwise leak into any position assertion here.
    sqlx::query("TRUNCATE order_submissions, order_rejections, oms_orders, position_adjustments")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

#[tokio::test]
#[ignore]
async fn fetch_orders_maps_one_row_to_one_order_view() {
    let pool = pool().await;
    sqlx::query(
        "INSERT INTO oms_orders
            (order_id, broker_order_id, instrument_id, side, status, origin,
             qty, filled_qty, avg_fill_px, limit_px, reason, ts_ns)
         VALUES
            ('o1', 'b1', 'BTC-USD.X', 1, 4, 1,
             '0.001'::numeric, '0.001'::numeric, '65806.2'::numeric, NULL, '', 42)",
    )
    .execute(&pool)
    .await
    .unwrap();

    let views = fetch_orders(&pool, None, 100).await.unwrap();

    assert_eq!(views.len(), 1);
    let v = &views[0];
    assert_eq!(v.order_id, "o1");
    assert_eq!(v.broker_order_id, "b1");
    assert_eq!(v.instrument_id, "BTC-USD.X");
    assert_eq!(v.side, "BUY");
    assert_eq!(v.status, "FILLED");
    assert_eq!(v.origin, "MANUAL");
    assert_eq!(v.qty, "0.001");
    assert_eq!(v.filled_qty, "0.001");
    assert_eq!(v.avg_fill_px.as_deref(), Some("65806.2"));
    assert_eq!(v.limit_px, None);
    assert_eq!(v.ts_ns, 42);
}

#[tokio::test]
#[ignore]
async fn fetch_orders_status_filter_excludes_non_matching_rows() {
    let pool = pool().await;
    for (oid, status) in [("o-new", 1i16), ("o-filled", 4i16)] {
        sqlx::query(
            "INSERT INTO oms_orders
                (order_id, broker_order_id, instrument_id, side, status, origin,
                 qty, filled_qty, ts_ns)
             VALUES ($1, 'b', 'AAPL.US', 1, $2, 1, '10'::numeric, '0'::numeric, 0)",
        )
        .bind(oid)
        .bind(status)
        .execute(&pool)
        .await
        .unwrap();
    }

    // status = 4 -> FILLED only.
    let filled = fetch_orders(&pool, Some(4), 100).await.unwrap();
    assert_eq!(filled.len(), 1);
    assert_eq!(filled[0].order_id, "o-filled");

    let all = fetch_orders(&pool, None, 100).await.unwrap();
    assert_eq!(all.len(), 2);
}
