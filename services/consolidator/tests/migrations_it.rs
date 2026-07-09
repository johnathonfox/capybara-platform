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
}
