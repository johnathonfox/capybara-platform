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

// ---- Gap #11: unconfirmed submissions ------------------------------------

use core_api::submit::submissions::{fetch_submissions, SubmissionFilter};

fn coid(n: u32) -> String {
    format!("capy-11000000-0000-4000-8000-{n:012}")
}

async fn submission(pool: &sqlx::PgPool, id: &str, status: &str, http: Option<i16>, age: &str) {
    sqlx::query(
        "INSERT INTO order_submissions
           (client_order_id, instrument_id, side, request, status, http_status, ts_submitted, updated_at)
         VALUES ($1, 'BTC-USD.X', 1,
                 '{\"order_type\":\"limit\",\"qty\":\"0.00010000\",\"limit_price\":\"64000.10\"}'::jsonb,
                 $2, $3, 0, now() - $4::interval)",
    )
    .bind(id)
    .bind(status)
    .bind(http)
    .bind(age)
    .execute(pool)
    .await
    .unwrap();
}

fn both(since_secs: i64) -> SubmissionFilter {
    SubmissionFilter::Statuses {
        statuses: vec!["pending", "failed"],
        since_secs,
    }
}

/// Sixty fresh failures cannot push one old pending row off a page of 50.
#[tokio::test]
#[ignore]
async fn pending_rows_sort_first_and_total_counts_every_match() {
    let pool = pool().await;
    submission(&pool, &coid(0), "pending", None, "3 hours").await;
    for n in 1..=60 {
        submission(&pool, &coid(n), "failed", Some(502), "1 minute").await;
    }
    submission(&pool, &coid(99), "submitted", Some(202), "1 minute").await;

    let (rows, total) = fetch_submissions(&pool, &both(86_400), 50).await.unwrap();
    assert_eq!(total, 61);
    assert_eq!(rows.len(), 50);
    assert_eq!(rows[0].client_order_id, coid(0));
    assert_eq!(rows[0].status, "pending");
    assert_eq!(rows[0].qty.as_deref(), Some("0.00010000"));
    assert_eq!(rows[0].limit_price.as_deref(), Some("64000.10"));
    assert!(
        rows[0].age_ms >= 3 * 3_600_000 - 5_000,
        "{}",
        rows[0].age_ms
    );
    assert!(rows.iter().all(|r| r.status != "submitted"));
}

/// A burst still in flight cannot push an older, settled pending row off
/// the page: pending rows come oldest first.
#[tokio::test]
#[ignore]
async fn the_oldest_pending_row_leads_the_page() {
    let pool = pool().await;
    submission(&pool, &coid(1), "pending", None, "2 hours").await;
    for n in 2..=60 {
        submission(&pool, &coid(n), "pending", None, "10 seconds").await;
    }
    let (rows, total) = fetch_submissions(&pool, &both(86_400), 50).await.unwrap();
    assert_eq!(total, 60);
    assert_eq!(
        rows[0].client_order_id,
        coid(1),
        "the settled one survives the cut"
    );
}

#[tokio::test]
#[ignore]
async fn old_failures_age_out_but_pending_rows_never_do() {
    let pool = pool().await;
    submission(&pool, &coid(1), "pending", None, "30 days").await;
    submission(&pool, &coid(2), "failed", Some(0), "2 days").await;
    submission(&pool, &coid(3), "failed", Some(502), "10 minutes").await;
    let (rows, total) = fetch_submissions(&pool, &both(86_400), 50).await.unwrap();
    let ids: Vec<_> = rows.iter().map(|r| r.client_order_id.clone()).collect();
    assert_eq!(total, 2);
    assert_eq!(ids, vec![coid(1), coid(3)]);
    let pending_only = SubmissionFilter::Statuses {
        statuses: vec!["pending"],
        since_secs: 86_400,
    };
    let (rows, _) = fetch_submissions(&pool, &pending_only, 50).await.unwrap();
    assert_eq!(rows.len(), 1);
}

#[tokio::test]
#[ignore]
async fn the_oms_ledger_status_comes_back_with_the_row() {
    let pool = pool().await;
    submission(&pool, &coid(1), "pending", None, "1 hour").await;
    sqlx::query(
        "INSERT INTO oms_orders (order_id, broker_order_id, instrument_id, side, status, origin,
                                 qty, filled_qty, ts_ns)
         VALUES ($1, 'b', 'BTC-USD.X', 1, 4, 1, 0.0001, 0.0001, 1)",
    )
    .bind(coid(1))
    .execute(&pool)
    .await
    .unwrap();
    let (rows, _) = fetch_submissions(&pool, &both(86_400), 50).await.unwrap();
    assert_eq!(rows[0].oms_status, Some(4));
    assert_eq!(
        rows[0]
            .oms_filled_qty
            .map(|d| d.normalize().to_string())
            .as_deref(),
        Some("0.0001")
    );
}

#[tokio::test]
#[ignore]
async fn ids_mode_returns_any_status() {
    let pool = pool().await;
    submission(&pool, &coid(1), "submitted", Some(202), "1 minute").await;
    submission(&pool, &coid(2), "rejected", Some(422), "1 minute").await;
    let ids = vec![coid(1), coid(2), coid(3)];
    let (rows, total) = fetch_submissions(&pool, &SubmissionFilter::Ids(ids.clone()), 50)
        .await
        .unwrap();
    assert_eq!(total, 2);
    assert_eq!(
        core_api::submit::submissions::missing_ids(&ids, &rows),
        vec![coid(3)]
    );
}

/// The list is pool-only: it answers with no submission arm built at all.
#[tokio::test]
#[ignore]
async fn the_list_route_answers_without_a_submission_arm() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;
    let db = pool().await;
    submission(&db, &coid(1), "pending", None, "10 minutes").await;
    let app =
        core_api::submit::submissions::router(core_api::submit::submissions::SubmissionsState {
            pool: db.clone(),
            settle: std::time::Duration::from_secs(240),
        });
    let resp = app
        .oneshot(
            Request::get("/orders/submissions")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["total"], 1);
    assert_eq!(v["settle_ms"], 240_000);
    assert_eq!(v["submissions"][0]["settled"], true, "{v}");
    assert_eq!(v["submissions"][0]["origin"], "MANUAL");
    assert!(v.get("missing_ids").is_none(), "{v}");
    let resp =
        core_api::submit::submissions::router(core_api::submit::submissions::SubmissionsState {
            pool: db,
            settle: std::time::Duration::from_secs(240),
        })
        .oneshot(
            Request::get("/orders/submissions?status=rejected")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}
