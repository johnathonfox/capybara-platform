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
    // ts_ns 0 keeps every fill at or before the sample adjustment's posting
    // time, which is the ordinary case: a fee always posts after its fill.
    insert_filled_at(pool, order_id, instrument_id, side, filled, 0).await;
}

async fn insert_filled_at(
    pool: &sqlx::PgPool,
    order_id: &str,
    instrument_id: &str,
    side: i16,
    filled: &str,
    ts_ns: i64,
) {
    sqlx::query(
        "INSERT INTO oms_orders (order_id, broker_order_id, instrument_id, side, status, origin, qty, filled_qty, ts_ns)
         VALUES ($1,'b',$2,$3,4,1,'10',$4::numeric,$5)",
    )
    .bind(order_id)
    .bind(instrument_id)
    .bind(side)
    .bind(filled)
    .bind(ts_ns)
    .execute(pool)
    .await
    .unwrap();
}

/// F-43, on the paper account's own records: 10 AMTD bought at $25 on
/// 2026-10-19 (fills 13:53Z), then AMTD's 1:60 reverse split posted at
/// 17:29:45Z as two legs. Ingested, they make the ledger the broker's
/// 0.166666667, and FIFO is handed split legs, never a zero-price sale.
#[tokio::test]
#[ignore]
async fn a_split_makes_the_ledger_the_brokers_quantity() {
    let pool = pool().await;
    let registry = contracts::registry::Registry::load_default().unwrap();
    let fills_ns = common::time::rfc3339_to_unix_ns("2026-10-19T13:53:20.069363Z").unwrap();
    insert_filled_at(&pool, "capy-amtd-buy", "AMTD.US", 1, "10", fills_ns).await;
    assert_eq!(sdb::net_position(&pool, "AMTD.US").await.unwrap(), d("10"));

    let page: Vec<Box<serde_json::value::RawValue>> =
        serde_json::from_str(include_str!("fixtures/alpaca_activities_split_amtd.json")).unwrap();
    for raw in &page {
        let leg = core_api::reconcile::activities::split_to_adjustment(raw, &registry)
            .unwrap()
            .unwrap();
        assert!(insert_adjustment(&pool, &leg).await.unwrap());
        assert!(
            !insert_adjustment(&pool, &leg).await.unwrap(),
            "a re-read is a no-op"
        );
    }

    assert_eq!(
        sdb::net_position(&pool, "AMTD.US").await.unwrap(),
        d("0.166666667"),
        "the broker's quantity"
    );
    let all = sdb::net_positions(&pool).await.unwrap();
    assert_eq!(all, vec![("AMTD.US".to_string(), d("0.166666667"))]);

    let fills = core_api::leaderboard::fetch_fills(&pool).await.unwrap();
    let legs: Vec<_> = fills
        .iter()
        .filter(|f| f.instrument_id == "AMTD.US" && f.price.is_zero())
        .map(|f| &f.source)
        .collect();
    assert_eq!(legs.len(), 2);
    assert!(
        legs.iter()
            .all(|s| matches!(s, core_api::leaderboard::fifo::FillSource::Split(_))),
        "split legs, not in-kind fees: {legs:?}"
    );
    clear(&pool).await;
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

/// An adjustment whose fills are NOT in the ledger must not be applied.
///
/// Found on the live rig 2026-08-06. `ingest_adjustments` walks a lookback
/// WINDOW, with no requirement that the fills a fee corrects are present. On a
/// fresh ledger pointed at an account with existing fee history, two CFEE rows
/// from two days earlier were applied to a brand-new position: broker said
/// `0.0001995`, the ledger said `0.0001990`. Silent over-correction, and the
/// first run of this feature against any real account would hit it.
///
/// The rule: an adjustment counts only when the instrument has a fill at or
/// before the adjustment's posting time. A fee always posts AFTER the fill it
/// belongs to, so this never rejects a legitimate correction.
#[tokio::test]
#[ignore]
async fn an_adjustment_with_no_preceding_fill_is_not_applied() {
    let pool = pool().await;

    // The fee posted at ts 100; the only fill happens LATER, at ts 500. The
    // fee therefore belongs to a trade this ledger has never seen.
    let mut stale = sample("stale-cfee");
    stale.ts_ns = 100;
    insert_adjustment(&pool, &stale).await.unwrap();
    insert_filled_at(&pool, "o-buy", "BTC-USD.X", 1, "0.0002", 500).await;

    assert_eq!(
        sdb::net_position(&pool, "BTC-USD.X").await.unwrap(),
        d("0.0002"),
        "a fee that predates every fill must not be subtracted"
    );

    // Once a fill precedes it, the same adjustment DOES apply.
    let mut owned = sample("owned-cfee");
    owned.ts_ns = 900;
    insert_adjustment(&pool, &owned).await.unwrap();
    assert_eq!(
        sdb::net_position(&pool, "BTC-USD.X").await.unwrap(),
        d("0.0001995"),
        "a fee posted after its fill must be subtracted"
    );

    let nets = sdb::net_positions(&pool).await.unwrap();
    let (_, net) = nets
        .iter()
        .find(|(id, _)| id == "BTC-USD.X")
        .expect("still listed");
    assert_eq!(
        *net,
        d("0.0001995"),
        "net_positions must agree with net_position"
    );

    clear(&pool).await;
}

/// LIVE. Ingests the paper account's REAL `CFEE` history and proves the parse
/// →resolve→insert chain against genuine broker payloads, not fixtures.
///
/// This exists because the four defects in the crypto protective-stop work were
/// invisible to 380 green tests and found only against the live broker. A
/// hand-written fixture cannot fail the way a real payload can.
///
/// Requires `ALPACA_KEY_ID` / `ALPACA_SECRET_KEY` alongside `SUBMIT_TEST_URL`;
/// skips cleanly when they are absent so CI is unaffected. Read-only at the
/// broker — it places nothing and cancels nothing.
#[tokio::test]
#[ignore]
async fn live_paper_cfee_history_ingests_and_is_idempotent() {
    let (Ok(key), Ok(secret)) = (
        std::env::var("ALPACA_KEY_ID"),
        std::env::var("ALPACA_SECRET_KEY"),
    ) else {
        eprintln!("skipping: ALPACA_KEY_ID/ALPACA_SECRET_KEY not set");
        return;
    };
    let pool = pool().await;
    let registry = contracts::registry::Registry::load_default().unwrap();
    let client = core_api::submit::alpaca::TradingClient::new(
        "https://paper-api.alpaca.markets".to_string(),
        "https://data.alpaca.markets".to_string(),
        key,
        secret,
        std::time::Duration::from_millis(300),
        std::time::Duration::from_secs(20),
        std::time::Duration::from_secs(10),
    );

    // A wide lookback so the account's existing fee history is in range.
    let after = common::time::unix_ns_to_rfc3339(
        common::time::now_unix_ns() - 30 * 24 * 3_600 * 1_000_000_000i64,
    );
    let rows = client
        .list_activities("CFEE", &after, None)
        .await
        .expect("live CFEE fetch");
    assert!(
        !rows.is_empty(),
        "expected real CFEE history on the account"
    );

    let mut kept = 0usize;
    let mut skipped = 0usize;
    let mut inserted = 0usize;
    for raw in &rows {
        match core_api::reconcile::activities::cfee_to_adjustment(raw, &registry) {
            Ok(Some(a)) => {
                kept += 1;
                assert!(
                    a.instrument_id.ends_with(".X"),
                    "a crypto fee must resolve to a canonical crypto id, got {}",
                    a.instrument_id
                );
                assert!(!a.qty_delta.is_zero(), "a kept row must move the position");
                if insert_adjustment(&pool, &a).await.unwrap() {
                    inserted += 1;
                }
            }
            Ok(None) => skipped += 1,
            Err(e) => panic!("real CFEE payload failed to parse: {e}"),
        }
    }
    eprintln!(
        "live CFEE: {} rows, {kept} kept, {skipped} skipped (cash leg), {inserted} inserted",
        rows.len()
    );
    assert!(kept > 0, "the in-kind leg must be present in real history");
    assert!(
        skipped > 0,
        "the cash leg must also be present, and must be skipped"
    );

    // Re-ingesting the identical payloads must insert NOTHING. This is the
    // property the primary key exists to guarantee, proven against real ids
    // rather than a fabricated one.
    let mut second_pass = 0usize;
    for raw in &rows {
        if let Ok(Some(a)) = core_api::reconcile::activities::cfee_to_adjustment(raw, &registry) {
            if insert_adjustment(&pool, &a).await.unwrap() {
                second_pass += 1;
            }
        }
    }
    assert_eq!(second_pass, 0, "re-ingest must be a no-op");

    clear(&pool).await;
}
