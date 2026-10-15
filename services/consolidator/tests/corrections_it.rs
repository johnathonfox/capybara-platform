//! #113: vendor trade corrections and cancels reach stored trades and bars,
//! whatever order the correction, the trade and the bar land in.
//!
//! Ignored by default; run with TIMESCALE_TEST_URL pointing at a throwaway
//! TimescaleDB. Each test owns a distinct instrument id so they can share one
//! database and rerun cleanly.

use chrono::DateTime;
use consolidator::corrections::{apply_for, rebuild_late, SkippedBar};
use consolidator::insert::{insert_bars, insert_trade_corrections, insert_trades};
use consolidator::rows::{BarRow, TradeCorrectionRow, TradeRow};
use rust_decimal::Decimal;
use sqlx::PgPool;

/// 2024-01-02T14:30:00Z, a minute boundary.
const MINUTE: i64 = 1_704_205_800_000_000_000;
const SOURCE: i16 = 1;
const EXCHANGE: &str = "V";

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
        exchange: Some(EXCHANGE.into()),
        conditions: vec!["@".into()],
        tape: "C".into(),
        bar_price: true,
        bar_volume: true,
    }
}

/// `trade` with sale conditions, eligibility derived as the trade writer
/// derives it (`F-25`).
fn print(
    instrument: &str,
    offset_ms: i64,
    price: &str,
    size: &str,
    seq: u64,
    conds: &[&str],
) -> TradeRow {
    let conditions: Vec<String> = conds.iter().map(|c| c.to_string()).collect();
    let rule = marketdata::eligibility::minute_bar(&conditions, "C");
    TradeRow {
        conditions,
        bar_price: rule.price,
        bar_volume: rule.volume,
        ..trade(instrument, offset_ms, price, size, seq)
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

/// The skip reasons reported for `instrument` (the window is shared by every
/// instrument the other tests leave behind at the same minute).
fn skips_for(skipped: &[SkippedBar], instrument: &str) -> Vec<String> {
    skipped
        .iter()
        .filter(|s| s.instrument_id == instrument)
        .map(|s| s.reason.clone())
        .collect()
}

/// A bar written the way tools/backfill writes one: no `emitted_trade_count`.
async fn insert_rest_bar(pool: &PgPool, b: &BarRow) {
    sqlx::query(
        "INSERT INTO md_bars_1m \
         (ts_open, instrument_id, span, source, ts_open_ns, open, high, low, close, volume, trade_count) \
         VALUES ($1, $2, '1m', $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(b.ts_open)
    .bind(&b.instrument_id)
    .bind(b.source)
    .bind(b.ts_open_ns)
    .bind(b.open)
    .bind(b.high)
    .bind(b.low)
    .bind(b.close)
    .bind(b.volume)
    .bind(b.trade_count)
    .execute(pool)
    .await
    .unwrap();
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
        exchange: of.exchange.clone().unwrap(),
        seq: of.seq,
    }
}

fn correction(of: &TradeRow, seq: u64, price: &str, size: &str) -> TradeCorrectionRow {
    TradeCorrectionRow {
        kind: 1,
        corrected: Some((Decimal::from(seq), d(price), d(size))),
        seq: Decimal::from(seq),
        ..cancel(of)
    }
}

/// What a flush does: insert, then apply corrections over the batch window.
/// As `persist.rs` flushes a batch: insert, apply corrections, then rebuild
/// any bar its late prints belong to (`F-36`).
async fn flush_trades(pool: &PgPool, rows: &[TradeRow]) -> Vec<SkippedBar> {
    insert_trades(pool, rows).await.unwrap();
    let skipped = apply_for(pool, rows.iter().map(|r| r.ts_event))
        .await
        .unwrap();
    rebuild_late(
        pool,
        rows.iter()
            .map(|r| (r.instrument_id.clone(), r.source, r.ts_event)),
    )
    .await
    .unwrap();
    skipped
}
async fn flush_bars(pool: &PgPool, rows: &[BarRow]) -> Vec<SkippedBar> {
    insert_bars(pool, rows).await.unwrap();
    let skipped = apply_for(pool, rows.iter().map(|r| r.ts_open))
        .await
        .unwrap();
    rebuild_late(
        pool,
        rows.iter()
            .map(|r| (r.instrument_id.clone(), r.source, r.ts_open)),
    )
    .await
    .unwrap();
    skipped
}
/// `rebuild_late` alone over `rows`' minutes: how many bars it rebuilt.
async fn rebuild_for(pool: &PgPool, rows: &[TradeRow]) -> u64 {
    rebuild_late(
        pool,
        rows.iter()
            .map(|r| (r.instrument_id.clone(), r.source, r.ts_event)),
    )
    .await
    .unwrap()
}
/// Returns the corrected bars the apply had to skip.
async fn flush_corrections(pool: &PgPool, rows: &[TradeCorrectionRow]) -> Vec<SkippedBar> {
    insert_trade_corrections(pool, rows).await.unwrap();
    apply_for(pool, rows.iter().map(|r| r.ts_event))
        .await
        .unwrap()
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

fn stored(open: &str, high: &str, low: &str, close: &str, volume: &str, n: i64) -> StoredBar {
    StoredBar {
        open: d(open),
        high: d(high),
        low: d(low),
        close: d(close),
        volume: d(volume),
        trade_count: n,
    }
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

/// The tape as corrected: `(seq, price, size)` of every unamended print.
async fn live_prints(pool: &PgPool, instrument: &str) -> Vec<(Decimal, Decimal, Decimal)> {
    sqlx::query_as(
        "SELECT seq, price, size FROM md_trades \
         WHERE instrument_id = $1 AND amended_kind IS NULL ORDER BY ts_event_ns, seq",
    )
    .bind(instrument)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn a_late_cancel_marks_the_print_and_rebuilds_its_bar() {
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
        stored("100.00", "101.00", "100.00", "101.00", "15", 2)
    );
    assert_eq!(live_prints(&pool, id).await.len(), 2);
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM md_trades WHERE instrument_id = $1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(kept, 3, "the busted print is kept, marked, not deleted");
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
        live_prints(&pool, id).await,
        [
            (d("1"), d("100.00"), d("10")),
            (d("9"), d("100.50"), d("4"))
        ]
    );

    flush_bars(&pool, &[bar_of(id, &trades)]).await;
    let corrected = stored("100.00", "100.50", "100.00", "100.50", "14", 2);
    assert_eq!(stored_bar(&pool, id).await.unwrap(), corrected);

    // Redelivery of everything changes nothing.
    flush_trades(&pool, &trades).await;
    flush_corrections(&pool, &[correction(&trades[1], 9, "100.50", "4")]).await;
    flush_bars(&pool, &[bar_of(id, &trades)]).await;
    assert_eq!(live_prints(&pool, id).await.len(), 2);
    assert_eq!(stored_bar(&pool, id).await.unwrap(), corrected);
}

/// Review finding 3: the old guard compared against a cumulative bust count, so
/// the SECOND correction to a minute, in a later flush, left the bar stale.
#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn two_corrections_to_one_minute_in_separate_flushes_both_reach_the_bar() {
    let id = "IT.CORR.TWICE";
    let pool = pool(id).await;
    let trades = [
        trade(id, 1_000, "100.00", "10", 1),
        trade(id, 2_000, "150.00", "7", 2),
        trade(id, 3_000, "50.00", "5", 3),
        trade(id, 4_000, "101.00", "2", 4),
    ];
    flush_trades(&pool, &trades).await;
    flush_bars(&pool, &[bar_of(id, &trades)]).await;

    flush_corrections(&pool, &[cancel(&trades[1])]).await;
    assert_eq!(
        stored_bar(&pool, id).await.unwrap(),
        stored("100.00", "101.00", "50.00", "101.00", "17", 3)
    );

    flush_corrections(&pool, &[correction(&trades[2], 7, "100.50", "5")]).await;
    assert_eq!(
        stored_bar(&pool, id).await.unwrap(),
        stored("100.00", "101.00", "100.00", "101.00", "17", 3)
    );

    // And a third, busting the rest, still applies.
    flush_corrections(&pool, &[cancel(&trades[0]), cancel(&trades[3])]).await;
    assert_eq!(
        stored_bar(&pool, id).await.unwrap(),
        stored("100.50", "100.50", "100.50", "100.50", "5", 1)
    );
}

/// A correction redelivered after the bar was rebuilt leaves it as rebuilt,
/// and so does the bar itself being redelivered.
#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn a_correction_replayed_after_the_bar_is_rebuilt_changes_nothing() {
    let id = "IT.CORR.REPLAY";
    let pool = pool(id).await;
    let trades = [
        trade(id, 1_000, "100.00", "10", 1),
        trade(id, 2_000, "150.00", "7", 2),
    ];
    flush_trades(&pool, &trades).await;
    flush_bars(&pool, &[bar_of(id, &trades)]).await;
    flush_corrections(&pool, &[cancel(&trades[1])]).await;
    let rebuilt = stored("100.00", "100.00", "100.00", "100.00", "10", 1);
    assert_eq!(stored_bar(&pool, id).await.unwrap(), rebuilt);

    let replayed = TradeCorrectionRow {
        ts_recv_ns: cancel(&trades[1]).ts_recv_ns + 60_000_000_000,
        ..cancel(&trades[1])
    };
    flush_corrections(&pool, &[replayed]).await;
    flush_bars(&pool, &[bar_of(id, &trades)]).await;
    flush_trades(&pool, &trades).await;
    assert_eq!(stored_bar(&pool, id).await.unwrap(), rebuilt);
}

/// A later correction of the SAME original supersedes the earlier replacement.
#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn a_second_correction_of_one_print_supersedes_the_first_replacement() {
    let id = "IT.CORR.SUPERSEDE";
    let pool = pool(id).await;
    let trades = [
        trade(id, 1_000, "100.00", "10", 1),
        trade(id, 2_000, "90.00", "4", 2),
    ];
    flush_trades(&pool, &trades).await;
    flush_bars(&pool, &[bar_of(id, &trades)]).await;
    flush_corrections(&pool, &[correction(&trades[1], 8, "95.00", "4")]).await;
    let later = TradeCorrectionRow {
        ts_recv_ns: correction(&trades[1], 9, "99.00", "4").ts_recv_ns + 1,
        ..correction(&trades[1], 9, "99.00", "4")
    };
    flush_corrections(&pool, &[later]).await;

    assert_eq!(
        live_prints(&pool, id).await,
        [(d("1"), d("100.00"), d("10")), (d("9"), d("99.00"), d("4"))]
    );
    assert_eq!(
        stored_bar(&pool, id).await.unwrap(),
        stored("100.00", "100.00", "99.00", "99.00", "14", 2)
    );
}

/// A REST bar (tools/backfill: no `emitted_trade_count`) is never rebuilt and
/// never dropped — not with a partial trade set under it, and not when the only
/// stored print in its minute is busted.
#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn a_rest_backfilled_bar_is_never_rebuilt_or_dropped() {
    let id = "IT.CORR.REST";
    let pool = pool(id).await;
    let unstored = [
        trade(id, 1_000, "100.00", "10", 1),
        trade(id, 2_000, "120.00", "10", 2),
        trade(id, 3_000, "110.00", "10", 3),
    ];
    let rest_bar = bar_of(id, &unstored);
    insert_rest_bar(&pool, &rest_bar).await;
    flush_trades(&pool, &unstored[..1]).await; // a partial trade set

    let skipped = flush_corrections(&pool, &[cancel(&unstored[1])]).await;
    assert_eq!(skips_for(&skipped, id), ["not_a_consolidator_bar"]);
    let untouched = stored("100.00", "120.00", "100.00", "110.00", "30", 3);
    assert_eq!(stored_bar(&pool, id).await.unwrap(), untouched);

    // Bust the only print stored for the minute: still not dropped.
    flush_corrections(&pool, &[cancel(&unstored[0])]).await;
    assert_eq!(stored_bar(&pool, id).await.unwrap(), untouched);
}

/// A consolidator bar whose trades are not all stored yet is not rebuilt from
/// the part that is; the trade flush that completes it applies the correction.
#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn a_bar_is_rebuilt_only_once_all_its_trades_are_stored() {
    let id = "IT.CORR.PARTIAL";
    let pool = pool(id).await;
    let trades = [
        trade(id, 1_000, "100.00", "10", 1),
        trade(id, 2_000, "150.00", "7", 2),
        trade(id, 3_000, "101.00", "5", 3),
    ];
    flush_trades(&pool, &trades[..2]).await;
    flush_bars(&pool, &[bar_of(id, &trades)]).await;
    let skipped = flush_corrections(&pool, &[cancel(&trades[1])]).await;
    assert_eq!(
        stored_bar(&pool, id).await.unwrap().high,
        d("150.00"),
        "not rebuilt from 2 of 3 trades"
    );
    assert_eq!(skips_for(&skipped, id), ["trades_not_all_stored"]);

    flush_trades(&pool, &trades[2..]).await;
    assert_eq!(
        stored_bar(&pool, id).await.unwrap(),
        stored("100.00", "101.00", "100.00", "101.00", "15", 2)
    );
}

/// Re-review HIGH: the trade writer stores prints the aggregator refused for an
/// already-emitted minute (a late print; #155's reconnect backfill). md_trades
/// then holds MORE delivered prints than the bar was emitted from. A later
/// correction must still rebuild the bar — from the superset, late print
/// included — not freeze it.
#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn a_late_print_after_emission_does_not_freeze_the_bar() {
    let id = "IT.CORR.LATE";
    let pool = pool(id).await;
    let emitted = [
        trade(id, 1_000, "100.00", "10", 1),
        trade(id, 2_000, "150.00", "7", 2),
    ];
    flush_trades(&pool, &emitted).await;
    flush_bars(&pool, &[bar_of(id, &emitted)]).await;
    let late = trade(id, 3_000, "99.00", "4", 3);
    flush_trades(&pool, std::slice::from_ref(&late)).await;

    let skipped = flush_corrections(&pool, &[cancel(&emitted[1])]).await;

    assert!(skips_for(&skipped, id).is_empty());
    assert_eq!(
        stored_bar(&pool, id).await.unwrap(),
        stored("100.00", "100.00", "99.00", "99.00", "14", 2),
        "rebuilt from the superset, late print included"
    );
}

/// Busting every EMITTED print of a minute that also holds a late live print
/// keeps the bar (rebuilt from the late print) rather than dropping it.
#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn a_bar_with_a_late_live_print_is_not_dropped() {
    let id = "IT.CORR.LATEKEEP";
    let pool = pool(id).await;
    let emitted = [trade(id, 1_000, "100.00", "10", 1)];
    flush_trades(&pool, &emitted).await;
    flush_bars(&pool, &[bar_of(id, &emitted)]).await;
    flush_trades(&pool, &[trade(id, 3_000, "99.00", "4", 3)]).await;

    flush_corrections(&pool, &[cancel(&emitted[0])]).await;

    assert_eq!(
        stored_bar(&pool, id).await.unwrap(),
        stored("99.00", "99.00", "99.00", "99.00", "4", 1)
    );
}

/// `F-36`: a print stored after its minute's bar was written (the aggregator
/// refused it as late; or a reconnect's REST backfill fetched it after the
/// minute closed) rebuilds the bar on its own flush, with no correction.
#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn a_late_print_rebuilds_its_bar_when_it_is_stored() {
    let id = "IT.LATE.STORED";
    let pool = pool(id).await;
    let emitted = [
        trade(id, 1_000, "100.00", "10", 1),
        trade(id, 2_000, "150.00", "7", 2),
    ];
    flush_trades(&pool, &emitted).await;
    flush_bars(&pool, &[bar_of(id, &emitted)]).await;
    assert_eq!(
        stored_bar(&pool, id).await.unwrap(),
        stored("100.00", "150.00", "100.00", "150.00", "17", 2),
        "a complete bar is left as emitted"
    );

    // Two late prints, one a new low, one the minute's last.
    let late = [
        trade(id, 3_000, "99.00", "4", 3),
        trade(id, 59_000, "120.00", "1", 4),
    ];
    flush_trades(&pool, &late).await;

    assert_eq!(
        stored_bar(&pool, id).await.unwrap(),
        stored("100.00", "150.00", "99.00", "120.00", "22", 4),
        "rebuilt from every stored print"
    );
    // Rebuilt once; the same minutes again change nothing.
    assert_eq!(rebuild_for(&pool, &late).await, 0);
}

/// `F-36`, the other order: the late print is stored first, the bar of the
/// prints the aggregator folded lands after. The bar's own flush rebuilds it.
#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn a_bar_stored_after_its_late_print_is_rebuilt_on_its_flush() {
    let id = "IT.LATE.BARLAST";
    let pool = pool(id).await;
    let late = trade(id, 2_000, "101.00", "3", 2);
    flush_trades(&pool, &[trade(id, 1_000, "100.00", "10", 1), late]).await;
    let folded = [trade(id, 1_000, "100.00", "10", 1)];
    flush_bars(&pool, &[bar_of(id, &folded)]).await;

    assert_eq!(
        stored_bar(&pool, id).await.unwrap(),
        stored("100.00", "101.00", "100.00", "101.00", "13", 2)
    );
}

/// `F-36`'s test is `delivered > emitted_trade_count`, and nothing weaker: a
/// bar whose prints are still being stored (the writers are separate
/// consumers) reads fewer, then equal, and is never touched.
#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn a_bar_whose_prints_are_still_arriving_is_left_alone() {
    let id = "IT.LATE.ARRIVING";
    let pool = pool(id).await;
    let all = [
        trade(id, 1_000, "100.00", "10", 1),
        trade(id, 2_000, "150.00", "7", 2),
        trade(id, 3_000, "90.00", "4", 3),
    ];
    let emitted = stored("100.00", "150.00", "90.00", "90.00", "21", 3);
    flush_bars(&pool, &[bar_of(id, &all)]).await;
    flush_trades(&pool, &all[..1]).await;
    assert_eq!(
        stored_bar(&pool, id).await.unwrap(),
        emitted,
        "fewer stored"
    );
    flush_trades(&pool, &all[1..]).await;
    assert_eq!(
        stored_bar(&pool, id).await.unwrap(),
        emitted,
        "as many stored"
    );
    assert_eq!(rebuild_for(&pool, &all).await, 0);
}

/// A late print that adds no volume (an official close, `M`) is not a print
/// the bar lacks: the backing count is `bar_volume` prints, as a bar's
/// `emitted_trade_count` is its trade count (`F-25`).
#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn a_late_print_that_adds_no_volume_does_not_rebuild_the_bar() {
    let id = "IT.LATE.NOVOL";
    let pool = pool(id).await;
    let emitted = [trade(id, 1_000, "100.00", "10", 1)];
    flush_trades(&pool, &emitted).await;
    flush_bars(&pool, &[bar_of(id, &emitted)]).await;
    let close = print(id, 59_000, "98.00", "500", 2, &["M"]);
    assert!(!close.bar_volume, "the fixture is a volume-less print");
    flush_trades(&pool, &[close]).await;

    assert_eq!(
        stored_bar(&pool, id).await.unwrap(),
        stored("100.00", "100.00", "100.00", "100.00", "10", 1)
    );
}

/// A REST bar from tools/backfill (no `emitted_trade_count`) is Alpaca's own
/// bar: a live print of its minute never rewrites it.
#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn a_rest_bar_is_never_rebuilt_from_late_prints() {
    let id = "IT.LATE.REST";
    let pool = pool(id).await;
    sqlx::query(
        "INSERT INTO md_bars_1m (ts_open, instrument_id, span, source, ts_open_ns, \
         open, high, low, close, volume, trade_count) \
         VALUES ($1, $2, '1m', $3, $4, 100, 100, 100, 100, 10, 1)",
    )
    .bind(DateTime::from_timestamp_nanos(MINUTE))
    .bind(id)
    .bind(SOURCE)
    .bind(MINUTE)
    .execute(&pool)
    .await
    .unwrap();
    flush_trades(
        &pool,
        &[
            trade(id, 1_000, "100.00", "10", 1),
            trade(id, 2_000, "80.00", "5", 2),
        ],
    )
    .await;

    assert_eq!(
        stored_bar(&pool, id).await.unwrap(),
        stored("100", "100", "100", "100", "10", 1)
    );
}

/// Re-review MEDIUM: md_trades compresses after 7 days. A correction applied
/// to a COMPRESSED chunk still marks, inserts the replacement and rebuilds.
#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn a_correction_applies_to_an_already_compressed_chunk() {
    let id = "IT.CORR.COMPRESSED";
    let pool = pool(id).await;
    let trades = [
        trade(id, 1_000, "100.00", "10", 1),
        trade(id, 2_000, "90.00", "4", 2),
        trade(id, 3_000, "150.00", "7", 3),
    ];
    flush_trades(&pool, &trades).await;
    flush_bars(&pool, &[bar_of(id, &trades)]).await;
    // Chunk by chunk, because the migrations' compression policy runs as a
    // background job and can compress a chunk between `if_not_compressed`'s
    // check and the work: that answers 42710 "already compressed", which is
    // the state this test wants, not a failure (CI, 2026-10-15).
    for table in ["md_trades", "md_bars_1m"] {
        let chunks: Vec<String> =
            sqlx::query_scalar(&format!("SELECT c::text FROM show_chunks('{table}') c"))
                .fetch_all(&pool)
                .await
                .unwrap();
        assert!(!chunks.is_empty(), "{table} has a chunk to compress");
        for chunk in chunks {
            match sqlx::query("SELECT compress_chunk($1::regclass, if_not_compressed => true)")
                .bind(&chunk)
                .execute(&pool)
                .await
            {
                Ok(_) => {}
                Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("42710") => {}
                Err(e) => panic!("compressing {chunk}: {e}"),
            }
        }
    }
    let still_compressed: bool = sqlx::query_scalar(
        "SELECT bool_and(is_compressed) FROM timescaledb_information.chunks \
         WHERE hypertable_name = 'md_trades' AND range_start <= $1 AND range_end > $1",
    )
    .bind(trades[0].ts_event)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(still_compressed, "the chunk under test is compressed");

    let skipped = flush_corrections(
        &pool,
        &[correction(&trades[1], 9, "100.50", "4"), cancel(&trades[2])],
    )
    .await;

    assert!(skips_for(&skipped, id).is_empty());
    assert_eq!(
        live_prints(&pool, id).await,
        [
            (d("1"), d("100.00"), d("10")),
            (d("9"), d("100.50"), d("4"))
        ]
    );
    assert_eq!(
        stored_bar(&pool, id).await.unwrap(),
        stored("100.00", "100.50", "100.00", "100.50", "14", 2)
    );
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

    assert!(live_prints(&pool, id).await.is_empty());
    assert_eq!(stored_bar(&pool, id).await, None);
}

/// Review finding 2: a trade id is "sent by the exchange". A cancel from
/// exchange N for id 7 must not touch exchange V's id 7 printed in the same
/// instant — nor a print stored before the exchange was recorded.
#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn a_correction_never_touches_another_exchanges_print_or_an_unknown_one() {
    let id = "IT.CORR.EXCH";
    let pool = pool(id).await;
    let on_v = trade(id, 1_000, "100.00", "10", 7);
    let unknown = TradeRow {
        exchange: None,
        ..trade(id, 2_000, "150.00", "7", 8)
    };
    flush_trades(&pool, &[on_v.clone_row(), unknown.clone_row()]).await;
    flush_bars(
        &pool,
        &[bar_of(id, &[on_v.clone_row(), unknown.clone_row()])],
    )
    .await;
    let before = stored_bar(&pool, id).await.unwrap();

    let same_id_other_exchange = TradeCorrectionRow {
        exchange: "N".into(),
        ..cancel(&on_v)
    };
    let names_unknown = TradeCorrectionRow {
        exchange: "V".into(),
        ..cancel(&TradeRow {
            exchange: Some("V".into()),
            ..unknown.clone_row()
        })
    };
    flush_corrections(&pool, &[same_id_other_exchange, names_unknown]).await;

    assert_eq!(
        live_prints(&pool, id).await.len(),
        2,
        "neither print marked"
    );
    assert_eq!(stored_bar(&pool, id).await.unwrap(), before);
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

/// `F-25`: a correction re-derives its bar by the aggregator's rules. The odd
/// lot at 90 adds volume and never becomes the low; the official close at 50
/// adds nothing; the replacement of the odd lot stays an odd lot.
#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn a_corrected_bar_is_rebuilt_by_the_same_eligibility_rules() {
    let id = "IT.CORR.ELIGIBLE";
    let pool = pool(id).await;
    let trades = [
        print(id, 1_000, "100.00", "10", 1, &["@"]),
        print(id, 2_000, "90.00", "5", 2, &["@", "I"]),
        print(id, 3_000, "150.00", "7", 3, &["@"]), // the bad print
        print(id, 4_000, "50.00", "0", 4, &["M"]),
        print(id, 5_000, "101.00", "3", 5, &["@"]),
    ];
    // The bar the aggregator emitted: eligible prices only, four volume prints.
    let bar = BarRow {
        open: d("100.00"),
        high: d("150.00"),
        low: d("100.00"),
        close: d("101.00"),
        volume: d("25"),
        trade_count: 4,
        ..bar_of(id, &trades)
    };
    flush_trades(&pool, &trades).await;
    flush_bars(&pool, &[bar]).await;

    flush_corrections(&pool, &[cancel(&trades[2])]).await;
    assert_eq!(
        stored_bar(&pool, id).await.unwrap(),
        stored("100.00", "101.00", "100.00", "101.00", "18", 3)
    );

    // A correction of the odd lot keeps it an odd lot.
    flush_corrections(&pool, &[correction(&trades[1], 22, "80.00", "6")]).await;
    assert_eq!(
        stored_bar(&pool, id).await.unwrap(),
        stored("100.00", "101.00", "100.00", "101.00", "19", 3)
    );
    let replacement: (Option<bool>, Option<bool>) = sqlx::query_as(
        "SELECT bar_price, bar_volume FROM md_trades WHERE instrument_id = $1 AND seq = 22",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(replacement, (Some(false), Some(true)));
}

/// `F-25`: the backing test counts prints that add volume, as the bar's
/// `emitted_trade_count` does. An official close stored in place of a missing
/// regular print must not make a partial minute look fully stored.
#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn a_print_that_adds_no_volume_does_not_back_a_bar() {
    let id = "IT.CORR.BACKING";
    let pool = pool(id).await;
    let all = [
        print(id, 1_000, "100.00", "10", 1, &["@"]),
        print(id, 2_000, "120.00", "5", 2, &["@"]),
    ];
    let bar = bar_of(id, &all); // emitted from two volume prints
                                // Only the first regular print is stored, plus an official close.
    let stored_prints = [
        all[0].clone_row(),
        print(id, 3_000, "50.00", "0", 3, &["M"]),
    ];
    flush_trades(&pool, &stored_prints).await;
    flush_bars(&pool, &[bar]).await;

    let skipped = flush_corrections(&pool, &[cancel(&all[0])]).await;
    assert_eq!(skips_for(&skipped, id), ["trades_not_all_stored"]);
    assert_eq!(
        stored_bar(&pool, id).await.unwrap(),
        stored("100.00", "120.00", "100.00", "120.00", "15", 2),
        "a partial minute is left as emitted"
    );
}

/// `F-25`: once only volume-only prints are left unamended, the minute has no
/// bar, as at Alpaca.
#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn a_bar_left_with_only_volume_prints_is_dropped() {
    let id = "IT.CORR.VOLONLY";
    let pool = pool(id).await;
    let trades = [
        print(id, 1_000, "100.00", "10", 1, &["@"]),
        print(id, 2_000, "99.00", "5", 2, &["@", "I"]),
    ];
    let bar = BarRow {
        open: d("100.00"),
        high: d("100.00"),
        low: d("100.00"),
        close: d("100.00"),
        volume: d("15"),
        trade_count: 2,
        ..bar_of(id, &trades)
    };
    flush_trades(&pool, &trades).await;
    flush_bars(&pool, &[bar]).await;
    flush_corrections(&pool, &[cancel(&trades[0])]).await;
    assert_eq!(stored_bar(&pool, id).await, None);
}

trait CloneRow {
    fn clone_row(&self) -> Self;
}

impl CloneRow for TradeRow {
    fn clone_row(&self) -> Self {
        TradeRow {
            ts_event: self.ts_event,
            instrument_id: self.instrument_id.clone(),
            source: self.source,
            ts_event_ns: self.ts_event_ns,
            ts_recv_ns: self.ts_recv_ns,
            price: self.price,
            size: self.size,
            seq: self.seq,
            exchange: self.exchange.clone(),
            conditions: self.conditions.clone(),
            tape: self.tape.clone(),
            bar_price: self.bar_price,
            bar_volume: self.bar_volume,
        }
    }
}

/// `F-17`: every statement that reaches `md_trades` must let TimescaleDB
/// exclude chunks outside the correction window.
///
/// This is deliberately a test about the PLAN, not the result. The statements
/// return the right answer either way — `a_correction_applies_to_an_already_
/// compressed_chunk` passes with and without the predicate — so a correctness
/// test cannot see this. What it costs when the predicate is missing was
/// measured on 2026-10-01: `Update on` every one of 32 chunks (30 of them
/// compressed) to match a corrections table of 7 rows, 182M dead tuples, and
/// 508 MiB/s of disk writes. Record:
/// `docs/verification/2026-10-01-write-amplification-root-cause.md`.
///
/// The window is one minute wide, so a correct plan touches the one chunk
/// holding it. The assertion allows a little slack for chunk boundaries but
/// stays far below the total chunk count.
///
/// Covers only the statements in `MD_TRADES_STATEMENTS`. `MARK_AMENDED` and
/// `MARK_SUPERSEDED` are excluded for the reason documented there: the same
/// predicate breaks correction application on a compressed chunk, so `F-17`
/// remains open for those two.
#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn every_md_trades_statement_excludes_chunks_outside_the_window() {
    let id = "IT.CORR.CHUNKS";
    let pool = pool(id).await;

    // Trades spread over months so md_trades has many chunks, not just one.
    for week in 0..12i64 {
        let ns = MINUTE + week * 7 * 86_400 * 1_000_000_000;
        let t = TradeRow {
            ts_event: DateTime::from_timestamp_nanos(ns),
            ts_event_ns: ns,
            ts_recv_ns: ns + 1,
            ..trade(id, 0, "100.00", "10", week as u64 + 1)
        };
        insert_trades(&pool, &[t]).await.expect("insert trade");
    }

    let total: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM timescaledb_information.chunks WHERE hypertable_name = 'md_trades'",
    )
    .fetch_one(&pool)
    .await
    .expect("count chunks");
    assert!(
        total >= 4,
        "need several chunks for this to mean anything, got {total}"
    );

    // EXPLAIN with a bind parameter yields a generic plan that lists every
    // chunk; TimescaleDB then excludes them at run time. The property this
    // asserts is that the predicate CAN exclude, so the window is substituted
    // as literals — exactly the values `apply_window` binds, via `t_bounds`.
    let first = DateTime::from_timestamp_nanos(MINUTE);
    let (t_lo, t_hi) = consolidator::corrections::t_bounds(first, first);

    // `REBUILD_LATE` (`F-36`) takes the flushed minutes as arrays as well.
    let late = consolidator::corrections::REBUILD_LATE_STATEMENT
        .replace("$1::text[]", &format!("ARRAY['{id}']::text[]"))
        .replace("$2::smallint[]", &format!("ARRAY[{SOURCE}]::smallint[]"))
        .replace(
            "$5::timestamptz[]",
            &format!("ARRAY['{}']::timestamptz[]", first.to_rfc3339()),
        );
    let statements = consolidator::corrections::MD_TRADES_STATEMENTS
        .iter()
        .map(|(name, sql)| (*name, sql.to_string()))
        .chain([("REBUILD_LATE", late)]);
    for (name, sql) in statements {
        let literal = sql
            .replace(
                "$1::timestamptz",
                &format!("'{}'::timestamptz", first.to_rfc3339()),
            )
            .replace(
                "$2::timestamptz",
                &format!("'{}'::timestamptz", first.to_rfc3339()),
            )
            .replace(
                "$3::timestamptz",
                &format!("'{}'::timestamptz", t_lo.to_rfc3339()),
            )
            .replace(
                "$4::timestamptz",
                &format!("'{}'::timestamptz", t_hi.to_rfc3339()),
            );
        assert!(
            !literal.contains('$'),
            "{name} still has a bind parameter after substitution"
        );

        let plan: Vec<String> = sqlx::query_scalar(&format!("EXPLAIN {literal}"))
            .fetch_all(&pool)
            .await
            .unwrap_or_else(|e| panic!("EXPLAIN {name}: {e}"));

        // A chunk can appear twice in one plan (an `Update on` target and the
        // scan under it), so count DISTINCT chunk names, not matching lines.
        let mut touched: Vec<&str> = plan
            .iter()
            .filter_map(|l| {
                let i = l.find("_hyper_")?;
                let rest = &l[i..];
                let end = rest.find("_chunk")? + "_chunk".len();
                Some(&rest[..end])
            })
            .collect();
        touched.sort_unstable();
        touched.dedup();
        let planned = touched.len();

        assert!(
            planned < total as usize,
            "{name} plans {planned} chunk nodes against {total} chunks — the \
             window is not reaching md_trades, so every chunk is scanned.\n{}",
            plan.join("\n")
        );
    }
}
