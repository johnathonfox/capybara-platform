//! Postgres-gated submission-ledger tests. Run with a throwaway postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test submit_db_it -- --ignored --test-threads=1`.
//!
//! **`--test-threads=1` is required, not optional.** Every test here calls
//! `pool()`, which TRUNCATEs the shared tables, so running them in parallel has
//! each test wiping the rows the others are mid-way through asserting on. The
//! failures that produces look exactly like a real regression in whatever you
//! just changed -- verified on 2026-08-04, when all six pre-existing tests
//! failed in parallel on an unmodified `main`.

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
    let first = db::write_ahead(&pool, "capy-x", &req(), None, None)
        .await
        .unwrap();
    assert!(matches!(first, db::WriteAhead::Inserted));
    let second = db::write_ahead(&pool, "capy-x", &req(), None, None)
        .await
        .unwrap();
    assert!(matches!(second, db::WriteAhead::Duplicate(_)));
}

#[tokio::test]
#[ignore]
async fn write_ahead_persists_strategy_id_for_a_bot_order_and_null_for_manual() {
    let pool = pool().await;

    // Bot order: strategy_id passed through the dedicated bind param.
    db::write_ahead(&pool, "capy-bot", &req(), Some("btc-reversion-v1"), Some(3))
        .await
        .unwrap();
    let bot_strategy_id: Option<String> = sqlx::query_scalar(
        "SELECT strategy_id FROM order_submissions WHERE client_order_id='capy-bot'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(bot_strategy_id.as_deref(), Some("btc-reversion-v1"));

    // Manual order: no strategy_id supplied -> column stays NULL.
    db::write_ahead(&pool, "capy-manual", &req(), None, None)
        .await
        .unwrap();
    let manual_strategy_id: Option<String> = sqlx::query_scalar(
        "SELECT strategy_id FROM order_submissions WHERE client_order_id='capy-manual'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(manual_strategy_id, None);
}

/// R-BL5's versioned attribution key, at the DB. THREE shapes are legal and
/// must stay distinguishable in the column: a registry-mode bot order carries
/// both id and version; a FILE-mode bot order carries an id with a NULL version
/// -- the "attributed to a strategy, version unrecorded" bucket, which must
/// never read as version 1; and a manual order carries neither.
#[tokio::test]
#[ignore]
async fn write_ahead_persists_strategy_version_and_keeps_null_distinct_from_one() {
    let pool = pool().await;

    async fn version_of(pool: &sqlx::PgPool, coid: &str) -> Option<i32> {
        sqlx::query_scalar(
            "SELECT strategy_version FROM order_submissions WHERE client_order_id=$1",
        )
        .bind(coid)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    db::write_ahead(&pool, "capy-v3", &req(), Some("btc-reversion-v1"), Some(3))
        .await
        .unwrap();
    assert_eq!(version_of(&pool, "capy-v3").await, Some(3));

    // File-mode bot: attributed, but no version recorded. NULL, not 1.
    db::write_ahead(&pool, "capy-vnull", &req(), Some("btc-reversion-v1"), None)
        .await
        .unwrap();
    assert_eq!(
        version_of(&pool, "capy-vnull").await,
        None,
        "an unrecorded version must persist as NULL, never be defaulted to 1"
    );

    db::write_ahead(&pool, "capy-vmanual", &req(), None, None)
        .await
        .unwrap();
    assert_eq!(version_of(&pool, "capy-vmanual").await, None);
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
async fn net_positions_returns_only_nonzero_nets_across_instruments() {
    use rust_decimal::Decimal;
    use std::str::FromStr;
    let pool = pool().await;
    // AAPL: buy 10, sell 4 -> net 6 (non-zero, included).
    // MSFT: buy 5, sell 5 -> net 0 (excluded).
    let rows = [
        ("o1", "AAPL.US", 1i16, "10"),
        ("o2", "AAPL.US", 2i16, "4"),
        ("o3", "MSFT.US", 1i16, "5"),
        ("o4", "MSFT.US", 2i16, "5"),
    ];
    for (oid, inst, side, filled) in rows {
        sqlx::query(
            "INSERT INTO oms_orders (order_id, broker_order_id, instrument_id, side, status, origin, qty, filled_qty, ts_ns)
             VALUES ($1,'b',$2,$3,4,1,'10',$4::numeric,0)")
            .bind(oid).bind(inst).bind(side).bind(filled).execute(&pool).await.unwrap();
    }
    let mut nets = db::net_positions(&pool).await.unwrap();
    nets.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(nets.len(), 1);
    assert_eq!(nets[0].0, "AAPL.US");
    assert_eq!(nets[0].1, Decimal::from_str("6").unwrap());
}

#[tokio::test]
#[ignore]
async fn pending_submissions_returns_only_pending_rows() {
    let pool = pool().await;
    db::write_ahead(&pool, "capy-pending", &req(), None, None)
        .await
        .unwrap();
    db::write_ahead(&pool, "capy-done", &req(), None, None)
        .await
        .unwrap();
    db::mark_submitted(&pool, "capy-done", "b-1", 200)
        .await
        .unwrap();
    let rows = db::pending_submissions(&pool).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].client_order_id, "capy-pending");
    assert!(rows[0].ts_submitted > 0);
}
