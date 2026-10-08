//! Gap #45: `GET /system/order-path` judges the newest submitted order by
//! which updates reached `oms_order_events`. Postgres-gated:
//! `SUBMIT_TEST_URL=... cargo test -p core-api --test system_order_path_db_it -- --ignored --test-threads=1`.

use axum::{body::Body, http::Request};
use core_api::order_path::{broker_update_facts, router, OrderPathState};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    sqlx::query("TRUNCATE oms_order_events, order_submissions, order_rejections, oms_orders, position_adjustments")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

/// A submitted order `age_s` seconds old.
async fn submitted(pool: &sqlx::PgPool, id: &str, age_s: i64, status: &str) {
    sqlx::query(
        "INSERT INTO order_submissions (client_order_id, instrument_id, side, request, status, ts_submitted)
         VALUES ($1, 'BTC-USD.X', 1, '{}', $3,
                 (extract(epoch from now())::bigint - $2) * 1000000000)",
    )
    .bind(id)
    .bind(age_s)
    .bind(status)
    .execute(pool)
    .await
    .unwrap();
}

async fn event(pool: &sqlx::PgPool, key: &str, order_id: &str) {
    sqlx::query(
        "INSERT INTO oms_order_events (idempotency_key, order_id, event, ts_ns) VALUES ($1, $2, 'fill', 1)",
    )
    .bind(key)
    .bind(order_id)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn the_newest_submitted_order_is_judged_by_its_own_updates() {
    let pool = pool().await;
    let f = broker_update_facts(&pool).await.unwrap();
    assert_eq!(f.last_submitted_age_secs, None, "empty");

    submitted(&pool, "capy-old", 600, "submitted").await;
    event(&pool, "stream:capy-old:fill:1", "capy-old").await;
    submitted(&pool, "capy-new", 300, "submitted").await;
    // A newer row that is still pending is not "submitted": ignored.
    submitted(&pool, "capy-pending", 10, "pending").await;

    let f = broker_update_facts(&pool).await.unwrap();
    assert!((295..=305).contains(&f.last_submitted_age_secs.unwrap()));
    assert!(
        !f.last_submitted_stream_seen,
        "the OLD order's stream event is not the new one's"
    );
    assert!(!f.last_submitted_reconcile_seen);
    assert!(f.last_stream_event_age_secs.is_some());
    assert_eq!(f.last_reconcile_event_age_secs, None);

    event(&pool, "recon:capy-new:fill:2", "capy-new").await;
    let f = broker_update_facts(&pool).await.unwrap();
    assert!(f.last_submitted_reconcile_seen && !f.last_submitted_stream_seen);

    event(&pool, "stream:capy-new:fill:3", "capy-new").await;
    let f = broker_update_facts(&pool).await.unwrap();
    assert!(f.last_submitted_stream_seen);
}

#[tokio::test]
#[ignore]
async fn the_route_answers_disabled_reconcile_and_the_update_kind() {
    let pool = pool().await;
    submitted(&pool, "capy-x", 600, "submitted").await;
    let app = router(OrderPathState {
        pool: pool.clone(),
        reconcile: None,
        stale_after_secs: 300,
        ack_grace_secs: 120,
    });
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/system/order-path")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(json["reconcile"]["kind"], "disabled", "{json}");
    assert_eq!(json["reconcile"]["enabled"], false);
    assert_eq!(json["broker_updates"]["kind"], "unconfirmed", "{json}");
    assert_eq!(json["broker_updates"]["last_submitted_stream_seen"], false);
}
