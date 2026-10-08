//! Postgres-gated `GET /orders/rejections` read-side tests (gap #10). Run with
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:5432/trading \
//!    cargo test -p core-api --test rejections_db_it -- --ignored --test-threads=1`.
//!
//! Seeds through the real writers (`db::write_ahead`, `db::record_rejection`)
//! rather than raw INSERTs, so a change to what the order path records is a
//! change this read sees.

use core_api::risk::request::OrderRequest;
use core_api::submit::db;
use core_api::submit::rejections::fetch_rejections;
use sqlx::postgres::PgPoolOptions;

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

fn req(instrument: &str, qty: &str, limit: Option<&str>) -> OrderRequest {
    OrderRequest {
        instrument_id: instrument.into(),
        side: "sell".into(),
        order_type: if limit.is_some() { "limit" } else { "market" }.into(),
        qty: Some(qty.into()),
        limit_price: limit.map(Into::into),
        time_in_force: "day".into(),
        ..Default::default()
    }
}

/// What `submit_order` does on a `Reject`: intent first, then the audit row.
async fn reject(
    pool: &sqlx::PgPool,
    id: &str,
    r: &OrderRequest,
    strategy: Option<(&str, i32)>,
    code: &str,
    ts_ns: i64,
) {
    db::write_ahead(
        pool,
        id,
        r,
        strategy.map(|(s, _)| s),
        strategy.map(|(_, v)| v),
    )
    .await
    .unwrap();
    db::record_rejection(
        pool,
        id,
        r,
        &[code],
        &serde_json::json!([format!("{code} message")]),
        ts_ns,
    )
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn lists_bot_and_manual_rejections_newest_first_with_attribution() {
    let pool = pool().await;
    reject(
        &pool,
        "capy-bot",
        &req("AAPL.US", "10", Some("190.50")),
        Some(("s1", 2)),
        "exceeds_qty",
        1,
    )
    .await;
    reject(
        &pool,
        "capy-man",
        &req("BTC-USD.X", "0.00010000", None),
        None,
        "stale_quote",
        2,
    )
    .await;

    let list = fetch_rejections(&pool, None, 100).await.unwrap();
    assert_eq!(list.total, 2);
    let ids: Vec<_> = list
        .rejections
        .iter()
        .map(|r| r.client_order_id.as_str())
        .collect();
    assert_eq!(ids, ["capy-man", "capy-bot"], "newest first");

    let man = &list.rejections[0];
    assert_eq!(man.strategy_id, None);
    assert_eq!(man.strategy_version, None);
    assert_eq!(
        man.qty.as_deref(),
        Some("0.00010000"),
        "verbatim, scale kept"
    );
    assert_eq!(man.violations[0].code, "stale_quote");
    assert_eq!(man.violations[0].message, "stale_quote message");

    let bot = &list.rejections[1];
    assert_eq!(bot.strategy_id.as_deref(), Some("s1"));
    assert_eq!(bot.strategy_version, Some(2));
    assert_eq!(bot.side.as_deref(), Some("sell"));
    assert_eq!(bot.order_type.as_deref(), Some("limit"));
    assert_eq!(bot.limit_price.as_deref(), Some("190.50"));
    assert_eq!(bot.ts_ns, 1);
}

#[tokio::test]
#[ignore]
async fn the_strategy_filter_keeps_only_that_strategy() {
    let pool = pool().await;
    reject(
        &pool,
        "capy-a",
        &req("AAPL.US", "1", None),
        Some(("s1", 1)),
        "x",
        1,
    )
    .await;
    reject(
        &pool,
        "capy-b",
        &req("AAPL.US", "1", None),
        Some(("s2", 1)),
        "x",
        2,
    )
    .await;
    reject(&pool, "capy-c", &req("AAPL.US", "1", None), None, "x", 3).await;

    let list = fetch_rejections(&pool, Some("s1"), 100).await.unwrap();
    assert_eq!(list.total, 1);
    assert_eq!(list.rejections[0].client_order_id, "capy-a");
}

/// `COUNT(*) OVER ()` runs before `LIMIT`: the total is every match, the
/// page is capped.
#[tokio::test]
#[ignore]
async fn total_counts_every_match_while_the_page_is_capped() {
    let pool = pool().await;
    for (i, id) in ["capy-1", "capy-2", "capy-3"].iter().enumerate() {
        reject(&pool, id, &req("AAPL.US", "1", None), None, "x", i as i64).await;
    }
    let list = fetch_rejections(&pool, None, 1).await.unwrap();
    assert_eq!(list.rejections.len(), 1);
    assert_eq!(list.total, 3);
    assert_eq!(list.rejections[0].client_order_id, "capy-3");

    let none = fetch_rejections(&pool, Some("nobody"), 100).await.unwrap();
    assert_eq!(none.total, 0);
    assert!(none.rejections.is_empty());
}

/// A rejection whose submission row is gone still lists, attributed from the
/// request echo.
#[tokio::test]
#[ignore]
async fn a_rejection_without_its_submission_row_still_lists() {
    let pool = pool().await;
    let mut r = req("AAPL.US", "5", None);
    r.strategy_id = Some("s9".into());
    r.strategy_version = Some(4);
    db::record_rejection(
        &pool,
        "capy-orphan",
        &r,
        &["x"],
        &serde_json::json!(["m"]),
        9,
    )
    .await
    .unwrap();

    let list = fetch_rejections(&pool, None, 100).await.unwrap();
    assert_eq!(list.total, 1);
    assert_eq!(list.rejections[0].strategy_id.as_deref(), Some("s9"));
    assert_eq!(list.rejections[0].strategy_version, Some(4));
    let filtered = fetch_rejections(&pool, Some("s9"), 100).await.unwrap();
    assert_eq!(filtered.total, 1);
}
