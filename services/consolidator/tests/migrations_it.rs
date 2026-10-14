//! Integration test: runs the real migrations against a throwaway TimescaleDB.
//! Ignored by default so plain `cargo test` needs no database. Run it with a
//! container up and TIMESCALE_TEST_URL pointing at it (see the plan's E2E task).

#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn migrations_create_four_hypertables() {
    let url = std::env::var("TIMESCALE_TEST_URL").expect("TIMESCALE_TEST_URL");
    let pool = sqlx::PgPool::connect(&url).await.expect("connect");
    consolidator::db::run_migrations(&pool)
        .await
        .expect("migrate");

    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM timescaledb_information.hypertables \
         WHERE hypertable_name IN ('md_trades','md_quotes','md_bars_1m','md_crypto_mid')",
    )
    .fetch_one(&pool)
    .await
    .expect("query hypertables");

    assert_eq!(count, 4);

    // Guard against a silent `compress_segmentby` typo: confirm compression is
    // actually configured with `instrument_id` as the segmentby column on all
    // four hypertables, not just that the hypertables exist.
    let segmentby_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM timescaledb_information.compression_settings \
         WHERE attname = 'instrument_id' AND segmentby_column_index IS NOT NULL \
         AND hypertable_name IN ('md_trades','md_quotes','md_bars_1m','md_crypto_mid')",
    )
    .fetch_one(&pool)
    .await
    .expect("query compression_settings");

    assert_eq!(
        segmentby_count, 4,
        "each hypertable must have instrument_id as a segmentby compression column"
    );
}

#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn insert_trades_is_idempotent() {
    use chrono::DateTime;
    use consolidator::insert::insert_trades;
    use consolidator::rows::TradeRow;
    use rust_decimal::Decimal;

    let url = std::env::var("TIMESCALE_TEST_URL").expect("TIMESCALE_TEST_URL");
    let pool = sqlx::PgPool::connect(&url).await.expect("connect");
    consolidator::db::run_migrations(&pool)
        .await
        .expect("migrate");

    // Isolate this test's rows so reruns are clean.
    sqlx::query("DELETE FROM md_trades WHERE instrument_id = 'IT.TEST'")
        .execute(&pool)
        .await
        .expect("cleanup");

    let row = TradeRow {
        ts_event: DateTime::from_timestamp_nanos(1_700_000_000_000_000_000),
        instrument_id: "IT.TEST".to_string(),
        source: 7,
        ts_event_ns: 1_700_000_000_000_000_000,
        ts_recv_ns: 1_700_000_000_000_000_050,
        price: Decimal::new(10025, 2), // 100.25
        size: Decimal::from(10u64),
        seq: Decimal::from(42u64),
        exchange: None,
        conditions: Vec::new(),
        tape: String::new(),
        bar_price: true,
        bar_volume: true,
    };

    let first = insert_trades(&pool, std::slice::from_ref(&row))
        .await
        .unwrap();
    let second = insert_trades(&pool, std::slice::from_ref(&row))
        .await
        .unwrap();

    assert_eq!(first, 1, "first insert writes the row");
    assert_eq!(
        second, 0,
        "duplicate is swallowed by ON CONFLICT DO NOTHING"
    );
}

/// F-11: the overnight gap statistics table.
///
/// Not a hypertable — one row per instrument, rewritten in place, never a time
/// series — so it is asserted on shape rather than on `timescaledb_information`.
#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn migrations_create_the_gap_stats_table_with_numeric_percentiles() {
    let url = std::env::var("TIMESCALE_TEST_URL").expect("TIMESCALE_TEST_URL");
    let pool = sqlx::PgPool::connect(&url).await.expect("connect");
    consolidator::db::run_migrations(&pool)
        .await
        .expect("migrate");

    let cols: Vec<(String, String)> = sqlx::query_as(
        "SELECT column_name, data_type FROM information_schema.columns \
         WHERE table_name = 'instrument_gap_stats' ORDER BY column_name",
    )
    .fetch_all(&pool)
    .await
    .expect("query columns");

    let names: Vec<&str> = cols.iter().map(|c| c.0.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "computed_at",
            "instrument_id",
            "p1_gap_pct",
            "p50_gap_pct",
            "p5_gap_pct",
            "p99_gap_pct",
            "sample_count",
            "window_end_ns",
            "window_start_ns",
        ]
    );

    // The percentiles are multiplied by a position's notional to produce a
    // dollar figure that gates an order, so they are money-adjacent. A
    // `double precision` here would put the gate back on a float, which is the
    // one rule this repo does not bend (CLAUDE.md principle #4).
    for name in ["p1_gap_pct", "p5_gap_pct", "p50_gap_pct", "p99_gap_pct"] {
        let c = cols.iter().find(|c| c.0 == name).expect(name);
        assert_eq!(c.1, "numeric", "{name} must be numeric, never a float");
    }
}
