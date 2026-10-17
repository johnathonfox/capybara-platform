//! Postgres-gated `GET /strategies/{id}/pnl` (gap #34): realized P&L per
//! version, read through the real registry router against a live pool.
//!
//! ```text
//! SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!   cargo test -p core-api --test strategy_pnl_db_it -- --ignored --test-threads=1
//! ```
//!
//! Each test trades its own made-up instrument id, so its FIFO book cannot
//! interleave with `leaderboard_db_it`'s `BTC-USD.X` and `ETH-USD.X` rows, or
//! with a failed earlier run. It deletes only its own rows. Run with
//! `--test-threads=1`: the partial-fill count is account-wide, and a
//! concurrent test inserting a partial would move it.

use axum::{body::Body, http::Request, http::StatusCode};
use core_api::leaderboard::fetch_metrics;
use core_api::strategy_registry::{router, StrategyRegistryState};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    pool
}

fn unique(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}-{nanos}")
}

/// One order row, and its submission when it is tagged.
#[allow(clippy::too_many_arguments)]
async fn order(
    pool: &sqlx::PgPool,
    order_id: &str,
    instrument: &str,
    side: i16,
    status: i16,
    filled: &str,
    px: &str,
    ts_ns: i64,
    tag: Option<(&str, Option<i32>)>,
) {
    if let Some((id, version)) = tag {
        sqlx::query(
            "INSERT INTO order_submissions
                (client_order_id, instrument_id, side, request, status, ts_submitted,
                 strategy_id, strategy_version)
             VALUES ($1, $2, $3, '{}'::jsonb, 'submitted', 0, $4, $5)",
        )
        .bind(order_id)
        .bind(instrument)
        .bind(side)
        .bind(id)
        .bind(version)
        .execute(pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO oms_orders
            (order_id, broker_order_id, instrument_id, side, status, origin,
             qty, filled_qty, avg_fill_px, ts_ns)
         VALUES ($1, $1, $2, $3, $4, 1, '1'::numeric, $5::numeric, $6::numeric, $7)",
    )
    .bind(order_id)
    .bind(instrument)
    .bind(side)
    .bind(status)
    .bind(filled)
    .bind(px)
    .bind(ts_ns)
    .execute(pool)
    .await
    .unwrap();
}

async fn cleanup(pool: &sqlx::PgPool, id: &str, instrument: &str) {
    for q in [
        "DELETE FROM oms_order_events WHERE order_id IN \
         (SELECT order_id FROM oms_orders WHERE instrument_id = $1)",
        "DELETE FROM order_submissions WHERE instrument_id = $1",
        "DELETE FROM oms_orders WHERE instrument_id = $1",
        "DELETE FROM strategy_handovers WHERE instrument_id = $1",
    ] {
        sqlx::query(q).bind(instrument).execute(pool).await.unwrap();
    }
    for q in [
        "DELETE FROM strategy_promotions WHERE id = $1",
        "DELETE FROM strategies WHERE id = $1",
    ] {
        sqlx::query(q).bind(id).execute(pool).await.unwrap();
    }
}

async fn get_pnl(pool: &sqlx::PgPool, id: &str) -> (StatusCode, serde_json::Value) {
    let app = router(StrategyRegistryState {
        pool: pool.clone(),
        bot_followed_equities: false,
    });
    let res = app
        .oneshot(
            Request::builder()
                .uri(format!("/strategies/{id}/pnl"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let body = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

const BUY: i16 = 1;
const SELL: i16 = 2;
const FILLED: i16 = 4;
const CANCELED: i16 = 5;

/// v1 buys 1@100, a handover re-bases it to v2 at 110, and an untagged close
/// leg sells 1@120. Separately, an order with no recorded version round-trips
/// 1@50 → 45. Expected:
/// - v2 +10, v1 +10, and the unrecorded bucket −5, as JSON `null`, not v1;
/// - a total of +15, which is exactly the leaderboard's figure;
/// - one handover.
#[tokio::test]
#[ignore]
async fn versions_split_the_leaderboard_figure_and_unrecorded_stays_null() {
    let pool = pool().await;
    let id = unique("it-pnl");
    let inst = format!("{id}.X");
    let inst2 = format!("{id}-b.X");

    sqlx::query("INSERT INTO strategies (id, version, spec, status) VALUES ($1, 1, $2, 0)")
        .bind(&id)
        .bind(serde_json::json!({"spec_version": "0.1", "id": id}))
        .execute(&pool)
        .await
        .unwrap();

    let o = |n: &str| format!("{id}-{n}");
    order(
        &pool,
        &o("open"),
        &inst,
        BUY,
        FILLED,
        "1",
        "100",
        1,
        Some((&id, Some(1))),
    )
    .await;
    sqlx::query(
        "INSERT INTO strategy_handovers
            (instrument_id, from_id, from_version, to_id, to_version, qty, mark_px, ts_ns)
         VALUES ($1, $2, 1, $2, 2, '1'::numeric, '110'::numeric, 2)",
    )
    .bind(&inst)
    .bind(&id)
    .execute(&pool)
    .await
    .unwrap();
    // The broker's bracket leg: no submission, so no strategy.
    order(&pool, &o("close"), &inst, SELL, FILLED, "1", "120", 3, None).await;
    // A file-mode bot: the id, no version.
    order(
        &pool,
        &o("u-open"),
        &inst2,
        BUY,
        FILLED,
        "1",
        "50",
        1,
        Some((&id, None)),
    )
    .await;
    order(
        &pool,
        &o("u-close"),
        &inst2,
        SELL,
        FILLED,
        "1",
        "45",
        2,
        None,
    )
    .await;

    let (status, j) = get_pnl(&pool, &id).await;
    assert_eq!(status, StatusCode::OK, "{j}");
    assert_eq!(j["attributed"], serde_json::json!(true));
    assert_eq!(
        j["by_version"],
        serde_json::json!([
            { "version": 2, "realized_pnl": "10" },
            { "version": 1, "realized_pnl": "10" },
            { "version": null, "realized_pnl": "-5" },
        ]),
        "{j}"
    );
    assert_eq!(j["realized_pnl_total"], serde_json::json!("15"));
    assert_eq!(j["handovers"], serde_json::json!(1));

    let board = fetch_metrics(&pool).await.unwrap();
    let row = board.iter().find(|m| m.id == id).expect("listed");
    assert_eq!(
        j["realized_pnl_total"].as_str(),
        Some(row.realized_pnl.to_string().as_str()),
        "the total is the leaderboard's own figure"
    );

    cleanup(&pool, &id, &inst).await;
    cleanup(&pool, &id, &inst2).await;
}

/// A `fill` or `partial_fill` event for `order_id` at `ts_ns`, as the OMS
/// logs one for every broker update it processes.
async fn fill_event(pool: &sqlx::PgPool, order_id: &str, event: &str, ts_ns: i64) {
    sqlx::query(
        "INSERT INTO oms_order_events (idempotency_key, order_id, event, ts_ns)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(format!("stream:{order_id}:{event}:{ts_ns}"))
    .bind(order_id)
    .bind(event)
    .bind(ts_ns)
    .execute(pool)
    .await
    .unwrap();
}

/// `F-23`. v1 buys 0.5 at 100 in a partial fill (event at 100), and the rest
/// of the order is CANCELLED at 300, so the row's `ts_ns` is the cancel. An
/// untagged close leg sells 0.5 at 110, filled at 200. The partial is counted,
/// placed at its FILL time, so the close matches it: v1 +5.
///
/// Before `F-23` the partial was left out (only `FILLED` rows were read) and
/// v1 had no rows; ordered at its cancel time instead, the close would have
/// opened a short at 200 that the buy closed at 300, crediting the untagged
/// close leg, not v1. On a second instrument the same shape with no fill
/// event falls back to the row's own `ts_ns` (150) and still matches: +5. An
/// order with a fill but no fill price is what remains uncountable, and the
/// view counts it account-wide.
#[tokio::test]
#[ignore]
async fn a_cancel_after_a_partial_fill_is_counted_at_its_fill_time() {
    let pool = pool().await;
    let id = unique("it-pnl-partial");
    let inst = format!("{id}.X");
    let inst2 = format!("{id}-b.X");
    let inst3 = format!("{id}-c.X");

    let (_, before) = get_pnl(&pool, &id).await;
    order(
        &pool,
        &format!("{id}-p"),
        &inst,
        BUY,
        CANCELED,
        "0.5",
        "100",
        300,
        Some((&id, Some(1))),
    )
    .await;
    fill_event(&pool, &format!("{id}-p"), "partial_fill", 100).await;
    order(
        &pool,
        &format!("{id}-c"),
        &inst,
        SELL,
        FILLED,
        "0.5",
        "110",
        200,
        None,
    )
    .await;

    // No fill event: the row's own time, 150, still precedes the close.
    order(
        &pool,
        &format!("{id}-p2"),
        &inst2,
        BUY,
        CANCELED,
        "0.5",
        "100",
        150,
        Some((&id, Some(1))),
    )
    .await;
    order(
        &pool,
        &format!("{id}-c2"),
        &inst2,
        SELL,
        FILLED,
        "0.5",
        "110",
        200,
        None,
    )
    .await;

    // A fill with no fill price: not countable, and counted as such.
    sqlx::query(
        "INSERT INTO oms_orders
            (order_id, broker_order_id, instrument_id, side, status, origin,
             qty, filled_qty, avg_fill_px, ts_ns)
         VALUES ($1, $1, $2, 1, 5, 1, '1'::numeric, '0.5'::numeric, NULL, 1)",
    )
    .bind(format!("{id}-np"))
    .bind(&inst3)
    .execute(&pool)
    .await
    .unwrap();

    let (status, after) = get_pnl(&pool, &id).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        after["by_version"],
        serde_json::json!([{ "version": 1, "realized_pnl": "10.0" }]),
        "{after}"
    );
    assert_eq!(
        after["filled_orders_not_counted"].as_i64().unwrap()
            - before["filled_orders_not_counted"].as_i64().unwrap(),
        1
    );
    assert_eq!(after["handovers"], serde_json::json!(0));

    cleanup(&pool, &id, &inst).await;
    cleanup(&pool, &id, &inst2).await;
    cleanup(&pool, &id, &inst3).await;
}
