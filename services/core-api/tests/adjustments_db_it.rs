//! Postgres-gated position-adjustment tests (B5-BL9). Run with a throwaway
//! postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test adjustments_db_it -- --ignored --test-threads=1`.
//!
//! **`--test-threads=1` is required, not optional** — same reason as
//! `submit_db_it.rs`: `pool()` TRUNCATEs shared tables, so parallel runs wipe
//! rows other tests are mid-way through asserting on, and the failures look
//! exactly like a real regression in whatever you just changed.

use core_api::submit::adjustments::{
    adjustments_for, insert_adjustment, PositionAdjustment, KIND_CRYPTO_FEE_IN_KIND,
};
use core_api::submit::db as sdb;
use rust_decimal::Decimal;
use sqlx::postgres::PgPoolOptions;
use std::str::FromStr;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    sqlx::query("TRUNCATE position_adjustments, oms_orders")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

/// Clear this file's rows at the END of a test, not just the start.
///
/// `leaderboard::fetch_fills` reads `position_adjustments` GLOBALLY, and
/// `leaderboard_db_it.rs` deliberately does not truncate (it isolates by unique
/// strategy id instead). A row left behind here therefore lands in that file's
/// FIFO lot book and shifts its realized P&L — observed 2026-08-06, when a
/// leftover `-0.0000005` turned an expected `70` into `69.9999850`. Truncating
/// only on the way IN protects this file and nothing else.
async fn clear(pool: &sqlx::PgPool) {
    sqlx::query("TRUNCATE position_adjustments, oms_orders")
        .execute(pool)
        .await
        .unwrap();
}

fn d(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

/// The in-kind fee Alpaca actually charged, as measured on 2026-08-06:
/// a 0.0002 BTC buy makes 0.0001995 available, so 0.0000005 is shaved.
fn sample(id: &str) -> PositionAdjustment {
    PositionAdjustment {
        broker_activity_id: id.to_string(),
        instrument_id: "BTC-USD.X".to_string(),
        qty_delta: d("-0.0000005"),
        price: d("63994.48"),
        kind: KIND_CRYPTO_FEE_IN_KIND,
        ts_ns: 1_785_903_690_064_828_000, // 2026-08-05T04:21:30.064828Z
    }
}

async fn insert_filled(
    pool: &sqlx::PgPool,
    order_id: &str,
    instrument_id: &str,
    side: i16,
    filled: &str,
) {
    sqlx::query(
        "INSERT INTO oms_orders (order_id, broker_order_id, instrument_id, side, status, origin, qty, filled_qty, ts_ns)
         VALUES ($1,'b',$2,$3,4,1,'10',$4::numeric,0)",
    )
    .bind(order_id)
    .bind(instrument_id)
    .bind(side)
    .bind(filled)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn insert_is_idempotent_on_broker_activity_id() {
    let pool = pool().await;
    let a = sample("20260805000000000::d317e6f6");
    assert!(
        insert_adjustment(&pool, &a).await.unwrap(),
        "first insert writes"
    );
    assert!(
        !insert_adjustment(&pool, &a).await.unwrap(),
        "re-ingesting the same activity id must be a no-op, not a duplicate row"
    );

    let rows = adjustments_for(&pool, "BTC-USD.X").await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].qty_delta, d("-0.0000005"));
    assert_eq!(rows[0].price, d("63994.48"));
    assert_eq!(rows[0].kind, KIND_CRYPTO_FEE_IN_KIND);
    clear(&pool).await;
}

#[tokio::test]
#[ignore]
async fn adjustments_are_scoped_to_their_instrument() {
    let pool = pool().await;
    insert_adjustment(&pool, &sample("a1")).await.unwrap();
    let mut eth = sample("a2");
    eth.instrument_id = "ETH-USD.X".to_string();
    insert_adjustment(&pool, &eth).await.unwrap();

    assert_eq!(adjustments_for(&pool, "BTC-USD.X").await.unwrap().len(), 1);
    assert_eq!(adjustments_for(&pool, "ETH-USD.X").await.unwrap().len(), 1);
    assert_eq!(adjustments_for(&pool, "SOL-USD.X").await.unwrap().len(), 0);
    clear(&pool).await;
}

/// The B5-BL9 symptom, end to end: a complete fee-shaved crypto round trip
/// must leave the book EXACTLY flat, not dusty.
#[tokio::test]
#[ignore]
async fn a_fee_shaved_round_trip_nets_to_exactly_zero() {
    let pool = pool().await;
    // Reported fills, exactly as the broker stated them.
    insert_filled(&pool, "o-buy", "BTC-USD.X", 1, "0.0002").await;
    insert_filled(&pool, "o-sell", "BTC-USD.X", 2, "0.0001995").await;

    // Without the adjustment the ledger keeps 0.0000005 forever.
    assert_eq!(
        sdb::net_position(&pool, "BTC-USD.X").await.unwrap(),
        d("0.0000005"),
        "precondition: the dust is real"
    );

    insert_adjustment(&pool, &sample("cfee-1")).await.unwrap();

    assert_eq!(
        sdb::net_position(&pool, "BTC-USD.X").await.unwrap(),
        Decimal::ZERO,
        "the in-kind fee must clear the dust exactly"
    );
    clear(&pool).await;
}

/// The panic-screen symptom that opened B5-BL9: a dust-only instrument must
/// stop being enumerated as something that needs closing.
#[tokio::test]
#[ignore]
async fn a_dust_only_instrument_drops_out_of_the_enumeration() {
    let pool = pool().await;
    insert_filled(&pool, "o-buy", "BTC-USD.X", 1, "0.0002").await;
    insert_filled(&pool, "o-sell", "BTC-USD.X", 2, "0.0001995").await;
    insert_adjustment(&pool, &sample("cfee-1")).await.unwrap();

    let nets = sdb::net_positions(&pool).await.unwrap();
    assert!(
        !nets.iter().any(|(id, _)| id == "BTC-USD.X"),
        "a flat instrument must not be enumerated: {nets:?}"
    );
    clear(&pool).await;
}

/// A real position must still enumerate — the correction must not be able to
/// hide one. This is the guard against over-correcting.
#[tokio::test]
#[ignore]
async fn a_real_position_still_enumerates_despite_an_adjustment() {
    let pool = pool().await;
    insert_filled(&pool, "o-buy", "BTC-USD.X", 1, "0.5").await;
    insert_adjustment(&pool, &sample("cfee-1")).await.unwrap();

    let nets = sdb::net_positions(&pool).await.unwrap();
    let (_, net) = nets
        .iter()
        .find(|(id, _)| id == "BTC-USD.X")
        .expect("still listed");
    assert_eq!(*net, d("0.4999995"));
    clear(&pool).await;
}
