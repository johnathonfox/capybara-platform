//! #113: vendor trade corrections and cancels reach stored trades and bars,
//! whatever order the correction, the trade and the bar land in.
//!
//! Ignored by default; run with TIMESCALE_TEST_URL pointing at a throwaway
//! TimescaleDB. Each test owns a distinct instrument id so they can share one
//! database and rerun cleanly.

use chrono::DateTime;
use consolidator::corrections::apply_for;
use consolidator::insert::{insert_bars, insert_trade_corrections, insert_trades};
use consolidator::rows::{BarRow, TradeCorrectionRow, TradeRow};
use rust_decimal::Decimal;
use sqlx::PgPool;

/// 2024-01-02T14:30:00Z, a minute boundary.
const MINUTE: i64 = 1_704_205_800_000_000_000;
const SOURCE: i16 = 1;

async fn pool(instrument: &str) -> PgPool {
    let url = std::env::var("TIMESCALE_TEST_URL").expect("TIMESCALE_TEST_URL");
    let pool = PgPool::connect(&url).await.expect("connect");
    consolidator::db::run_migrations(&pool)
        .await
        .expect("migrate");
    for table in ["md_trades", "md_bars_1m", "md_trade_corrections"] {
        sqlx::query(&format!("DELETE FROM {table} WHERE instrument_id = $1"))
            .bind(instrument)
            .execute(&pool)
            .await
            .expect("cleanup");
    }
    pool
}

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

fn trade(instrument: &str, offset_ms: i64, price: &str, size: &str, seq: u64) -> TradeRow {
    let ns = MINUTE + offset_ms * 1_000_000;
    TradeRow {
        ts_event: DateTime::from_timestamp_nanos(ns),
        instrument_id: instrument.into(),
        source: SOURCE,
        ts_event_ns: ns,
        ts_recv_ns: ns + 1,
        price: d(price),
        size: d(size),
        seq: Decimal::from(seq),
    }
}

/// The bar the aggregator would have emitted for `trades` (in order).
fn bar_of(instrument: &str, trades: &[TradeRow]) -> BarRow {
    BarRow {
        ts_open: DateTime::from_timestamp_nanos(MINUTE),
        instrument_id: instrument.into(),
        span: "1m".into(),
        source: SOURCE,
        ts_open_ns: MINUTE,
        open: trades.first().unwrap().price,
        high: trades.iter().map(|t| t.price).max().unwrap(),
        low: trades.iter().map(|t| t.price).min().unwrap(),
        close: trades.last().unwrap().price,
        volume: trades.iter().map(|t| t.size).sum(),
        trade_count: trades.len() as i64,
    }
}

fn cancel(of: &TradeRow) -> TradeCorrectionRow {
    TradeCorrectionRow {
        ts_event: of.ts_event,
        instrument_id: of.instrument_id.clone(),
        source: of.source,
        ts_event_ns: of.ts_event_ns,
        ts_recv_ns: of.ts_event_ns + 5_000_000_000,
        kind: 2,
        orig_seq: of.seq,
        orig_price: of.price,
        orig_size: of.size,
        corrected: None,
    }
}

fn correction(of: &TradeRow, seq: u64, price: &str, size: &str) -> TradeCorrectionRow {
    TradeCorrectionRow {
        kind: 1,
        corrected: Some((Decimal::from(seq), d(price), d(size))),
        ..cancel(of)
    }
}

/// What a flush does: insert, then apply corrections over the batch window.
async fn flush_trades(pool: &PgPool, rows: &[TradeRow]) {
    insert_trades(pool, rows).await.unwrap();
    apply_for(pool, rows.iter().map(|r| r.ts_event))
        .await
        .unwrap();
}
async fn flush_bars(pool: &PgPool, rows: &[BarRow]) {
    insert_bars(pool, rows).await.unwrap();
    apply_for(pool, rows.iter().map(|r| r.ts_open))
        .await
        .unwrap();
}
async fn flush_corrections(pool: &PgPool, rows: &[TradeCorrectionRow]) {
    insert_trade_corrections(pool, rows).await.unwrap();
    apply_for(pool, rows.iter().map(|r| r.ts_event))
        .await
        .unwrap();
}

#[derive(Debug, PartialEq, sqlx::FromRow)]
struct StoredBar {
    open: Decimal,
    high: Decimal,
    low: Decimal,
    close: Decimal,
    volume: Decimal,
    trade_count: i64,
}

async fn stored_bar(pool: &PgPool, instrument: &str) -> Option<StoredBar> {
    sqlx::query_as(
        "SELECT open, high, low, close, volume, trade_count FROM md_bars_1m \
         WHERE instrument_id = $1",
    )
    .bind(instrument)
    .fetch_optional(pool)
    .await
    .unwrap()
}

async fn stored_seqs(pool: &PgPool, instrument: &str) -> Vec<(Decimal, Decimal, Decimal)> {
    sqlx::query_as(
        "SELECT seq, price, size FROM md_trades WHERE instrument_id = $1 ORDER BY ts_event_ns, seq",
    )
    .bind(instrument)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn a_late_cancel_removes_the_print_and_rebuilds_its_bar() {
    let id = "IT.CORR.CANCEL";
    let pool = pool(id).await;
    let trades = [
        trade(id, 1_000, "100.00", "10", 1),
        trade(id, 2_000, "150.00", "7", 2), // the bad print: sets the high
        trade(id, 3_000, "101.00", "5", 3),
    ];
    flush_trades(&pool, &trades).await;
    flush_bars(&pool, &[bar_of(id, &trades)]).await;
    assert_eq!(stored_bar(&pool, id).await.unwrap().high, d("150.00"));

    flush_corrections(&pool, &[cancel(&trades[1])]).await;

    assert_eq!(
        stored_bar(&pool, id).await.unwrap(),
        StoredBar {
            open: d("100.00"),
            high: d("101.00"),
            low: d("100.00"),
            close: d("101.00"),
            volume: d("15"),
            trade_count: 2,
        }
    );
    assert_eq!(stored_seqs(&pool, id).await.len(), 2);
}

/// The correction arrives FIRST, then the print it names, then the bar that
/// still carries the original price. Every later flush re-applies it.
#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn a_correction_that_lands_before_its_print_and_bar_still_applies() {
    let id = "IT.CORR.EARLY";
    let pool = pool(id).await;
    let trades = [
        trade(id, 1_000, "100.00", "10", 1),
        trade(id, 2_000, "90.00", "4", 2), // corrected to 100.50 x 4, seq 9
    ];
    flush_corrections(&pool, &[correction(&trades[1], 9, "100.50", "4")]).await;
    flush_trades(&pool, &trades).await;
    assert_eq!(
        stored_seqs(&pool, id).await,
        [
            (d("1"), d("100.00"), d("10")),
            (d("9"), d("100.50"), d("4"))
        ]
    );

    flush_bars(&pool, &[bar_of(id, &trades)]).await;
    assert_eq!(
        stored_bar(&pool, id).await.unwrap(),
        StoredBar {
            open: d("100.00"),
            high: d("100.50"),
            low: d("100.00"),
            close: d("100.50"),
            volume: d("14"),
            trade_count: 2,
        }
    );

    // Redelivery of everything changes nothing.
    flush_trades(&pool, &trades).await;
    flush_corrections(&pool, &[correction(&trades[1], 9, "100.50", "4")]).await;
    assert_eq!(stored_seqs(&pool, id).await.len(), 2);
    assert_eq!(stored_bar(&pool, id).await.unwrap().low, d("100.00"));
}

/// A bar with no md_trades beneath it (tools/backfill writes REST bars) is
/// not rebuilt from nothing.
#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn a_bar_md_trades_cannot_rebuild_is_left_alone() {
    let id = "IT.CORR.REST";
    let pool = pool(id).await;
    let unstored = [
        trade(id, 1_000, "100.00", "10", 1),
        trade(id, 2_000, "120.00", "10", 2),
        trade(id, 3_000, "110.00", "10", 3),
    ];
    let rest_bar = bar_of(id, &unstored);
    flush_bars(&pool, &[rest_bar]).await;
    flush_trades(&pool, &unstored[..1]).await; // a partial trade set

    flush_corrections(&pool, &[cancel(&unstored[1])]).await;

    let bar = stored_bar(&pool, id).await.unwrap();
    assert_eq!((bar.high, bar.trade_count), (d("120.00"), 3));
}

#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn busting_the_only_print_of_a_minute_removes_its_bar() {
    let id = "IT.CORR.EMPTY";
    let pool = pool(id).await;
    let only = [trade(id, 1_000, "100.00", "10", 1)];
    flush_trades(&pool, &only).await;
    flush_bars(&pool, &[bar_of(id, &only)]).await;

    flush_corrections(&pool, &[cancel(&only[0])]).await;

    assert!(stored_seqs(&pool, id).await.is_empty());
    assert_eq!(stored_bar(&pool, id).await, None);
}

/// Two copies of one correction in a single batch (an at-least-once
/// redelivery) must not fail the flush — a failed flush retries forever.
#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn a_duplicated_correction_in_one_batch_does_not_wedge_the_flush() {
    let id = "IT.CORR.DUP";
    let pool = pool(id).await;
    let t = trade(id, 1_000, "100.00", "10", 1);
    let c = cancel(&t);
    let redelivered = TradeCorrectionRow {
        ts_recv_ns: c.ts_recv_ns + 1,
        ..cancel(&t)
    };
    flush_corrections(&pool, &[c, redelivered]).await;
}
