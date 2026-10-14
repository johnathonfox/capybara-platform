//! Gap #13: who placed each order, and which orders came from a trade idea.
//! Postgres-gated like the other `*_it.rs`:
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:5432/trading \
//!    cargo test -p core-api --test order_attribution_it -- --ignored --test-threads=1`.
//!
//! Submissions are written through the real `db::write_ahead`; broker rows are
//! inserted the way `orders_db_it.rs` inserts them.

use std::sync::Arc;

use axum::{body::Body, http::Request};
use core_api::ideas::{router, IdeasConfig, IdeasState};
use core_api::risk::request::OrderRequest;
use core_api::submit::db;
use core_api::submit::orders::fetch_orders;
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    sqlx::query("TRUNCATE order_submissions, order_rejections, oms_orders, position_adjustments")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

fn req(strategy: Option<(&str, i32)>, idea: Option<&str>) -> OrderRequest {
    OrderRequest {
        instrument_id: "BTC-USD.X".into(),
        side: "buy".into(),
        order_type: "market".into(),
        qty: Some("0.001".into()),
        time_in_force: "gtc".into(),
        strategy_id: strategy.map(|(s, _)| s.to_string()),
        strategy_version: strategy.map(|(_, v)| v),
        idea_id: idea.map(Into::into),
        ..Default::default()
    }
}

async fn submit(pool: &sqlx::PgPool, id: &str, r: &OrderRequest) {
    db::write_ahead(pool, id, r, r.strategy_id.as_deref(), r.strategy_version)
        .await
        .unwrap();
}

/// A broker row. `origin`: 1 manual, 2 bot, 3 external. `age_s` orders the
/// page: larger is older.
async fn oms(pool: &sqlx::PgPool, order_id: &str, origin: i16, status: i16, age_s: i64) {
    sqlx::query(
        "INSERT INTO oms_orders
            (order_id, broker_order_id, instrument_id, side, status, origin,
             qty, filled_qty, avg_fill_px, limit_px, reason, ts_ns, updated_at)
         VALUES ($1, 'b-' || $1, 'BTC-USD.X', 1, $3, $2,
                 0.001, 0, NULL, NULL, '', 42, now() - make_interval(secs => $4))",
    )
    .bind(order_id)
    .bind(origin)
    .bind(status)
    .bind(age_s as f64)
    .execute(pool)
    .await
    .unwrap();
}

const IDEA: &str = "idea_0123456789abcdef0123456789abcdef";
const OTHER_IDEA: &str = "idea_ffffffffffffffffffffffffffffffff";

#[tokio::test]
#[ignore]
async fn the_blotter_rows_carry_strategy_version_and_idea() {
    let pool = pool().await;
    submit(&pool, "capy-bot", &req(Some(("mom-1", 3)), None)).await;
    submit(&pool, "capy-idea", &req(None, Some(IDEA))).await;
    oms(&pool, "capy-bot", 2, 4, 5).await;
    oms(&pool, "capy-idea", 1, 4, 4).await;
    // Protective legs of the bot entry: attempts 0 and 2.
    oms(&pool, "capy-bot-prot-0", 2, 2, 3).await;
    oms(&pool, "capy-bot-prot-2", 2, 2, 2).await;
    // Placed elsewhere: no submission row.
    oms(&pool, "dashboard-order", 3, 2, 1).await;

    let views = fetch_orders(&pool, None, 100).await.unwrap();
    let by = |id: &str| views.iter().find(|v| v.order_id == id).unwrap().clone();

    let bot = by("capy-bot");
    assert_eq!(bot.strategy_id.as_deref(), Some("mom-1"));
    assert_eq!(bot.strategy_version, Some(3));
    assert_eq!(bot.idea_id, None);
    for leg in ["capy-bot-prot-0", "capy-bot-prot-2"] {
        let v = by(leg);
        assert_eq!(v.strategy_id.as_deref(), Some("mom-1"), "{leg}");
        assert_eq!(v.strategy_version, Some(3), "{leg}");
    }
    let idea = by("capy-idea");
    assert_eq!(idea.idea_id.as_deref(), Some(IDEA));
    assert_eq!(idea.strategy_id, None);
    let ext = by("dashboard-order");
    assert_eq!((ext.strategy_id, ext.idea_id), (None, None));
}

/// The page is limited before the lookup, and the newest row is still
/// attributed.
#[tokio::test]
#[ignore]
async fn the_limit_applies_first_and_keeps_attribution() {
    let pool = pool().await;
    for (i, id) in ["capy-a", "capy-b", "capy-c"].iter().enumerate() {
        submit(&pool, id, &req(Some(("s1", 1)), None)).await;
        oms(&pool, id, 2, 4, 10 - i as i64).await;
    }
    let views = fetch_orders(&pool, None, 1).await.unwrap();
    assert_eq!(views.len(), 1);
    assert_eq!(views[0].order_id, "capy-c");
    assert_eq!(views[0].strategy_id.as_deref(), Some("s1"));
}

async fn get(pool: &sqlx::PgPool, uri: &str) -> (u16, serde_json::Value) {
    let app = router(IdeasState {
        pool: pool.clone(),
        cfg: Arc::new(IdeasConfig::from_env()),
    });
    let resp = app
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status().as_u16();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
#[ignore]
async fn an_ideas_attempts_list_with_or_without_a_broker_order() {
    let pool = pool().await;
    // Refused by risk: a submission row, no broker row.
    submit(&pool, "capy-refused", &req(None, Some(IDEA))).await;
    sqlx::query(
        "UPDATE order_submissions SET status = 'rejected' WHERE client_order_id = 'capy-refused'",
    )
    .execute(&pool)
    .await
    .unwrap();
    // Placed and projected, with two post-fill protective attempts.
    submit(&pool, "capy-placed", &req(None, Some(IDEA))).await;
    sqlx::query(
        "UPDATE order_submissions SET status = 'submitted', protective_attempt = 1,
                ts_submitted = ts_submitted + 1
          WHERE client_order_id = 'capy-placed'",
    )
    .execute(&pool)
    .await
    .unwrap();
    oms(&pool, "capy-placed", 1, 4, 3).await;
    oms(&pool, "capy-placed-prot-0", 1, 5, 2).await;
    oms(&pool, "capy-placed-prot-1", 1, 2, 1).await;
    // Not this idea's.
    submit(&pool, "capy-other", &req(None, Some(OTHER_IDEA))).await;
    submit(&pool, "capy-manual", &req(None, None)).await;

    let (status, json) = get(&pool, &format!("/ideas/{IDEA}/orders")).await;
    assert_eq!(status, 200, "{json}");
    let rows = json.as_array().unwrap();
    let ids: Vec<_> = rows
        .iter()
        .map(|r| r["client_order_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        ["capy-placed", "capy-refused"],
        "newest first, this idea only"
    );

    let placed = &rows[0];
    assert_eq!(placed["submission_status"], "submitted");
    assert_eq!(placed["side"], "BUY");
    assert_eq!(placed["order"]["order_id"], "capy-placed");
    assert_eq!(placed["order"]["idea_id"], IDEA);
    let legs: Vec<_> = placed["protective_legs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["order_id"].as_str().unwrap())
        .collect();
    assert_eq!(legs, ["capy-placed-prot-0", "capy-placed-prot-1"]);

    let refused = &rows[1];
    assert_eq!(refused["submission_status"], "rejected");
    assert!(refused["order"].is_null());
    assert_eq!(refused["protective_legs"], serde_json::json!([]));

    let (status, json) = get(&pool, "/ideas/idea_00000000000000000000000000000000/orders").await;
    assert_eq!((status, json), (200, serde_json::json!([])));
    let (status, _) = get(&pool, "/ideas/not-an-idea/orders").await;
    assert_eq!(status, 404);
}
