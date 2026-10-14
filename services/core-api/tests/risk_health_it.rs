//! Gap #47: the risk-health probe counts the gap statistics the risk path
//! would actually use, and reports a reachable-but-empty table as stale.
//! Postgres-gated (`SUBMIT_TEST_URL`). `instrument_gap_stats` lives in the
//! marketdata database (consolidator migrations), so it is stood in for by a
//! TEMP table with the columns the probe reads, on a one-connection pool so
//! every statement sees it.

use std::time::Duration;

use core_api::risk_health::{probe_once, usable_gap_rows, ProbeDeps, RiskHealth};
use sqlx::postgres::PgPoolOptions;

async fn pool_with_table() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .unwrap();
    sqlx::query(
        "CREATE TEMP TABLE instrument_gap_stats (
            instrument_id text PRIMARY KEY,
            sample_count  int NOT NULL,
            computed_at   timestamptz NOT NULL DEFAULT now())",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool
}

const MAX_AGE: Duration = Duration::from_secs(60 * 60 * 24 * 30);

#[tokio::test]
#[ignore]
async fn only_fresh_well_sampled_rows_count_as_usable() {
    let pool = pool_with_table().await;
    sqlx::query(
        "INSERT INTO instrument_gap_stats (instrument_id, sample_count, computed_at) VALUES
           ('SOXL.US', 746, now() - interval '1 day'),
           ('SPY.US',  10,  now() - interval '1 day'),
           ('MSFT.US', 746, now() - interval '45 days')",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(usable_gap_rows(&pool, 100, MAX_AGE).await.unwrap(), 1);
}

#[tokio::test]
#[ignore]
async fn the_probe_marks_an_empty_or_stale_table_and_clears_when_fresh() {
    let pool = pool_with_table().await;
    let health = RiskHealth::new(None, Some(true));
    let deps = ProbeDeps {
        quote_cache: None,
        marketdata: Some(pool.clone()),
        gap_min_samples: 100,
        gap_max_age: MAX_AGE,
        trading: None,
    };

    probe_once(&health, &deps).await;
    assert_eq!(health.degraded(), ["gap_stats_stale"], "an empty table");

    sqlx::query(
        "INSERT INTO instrument_gap_stats VALUES ('SOXL.US', 746, now() - interval '60 days')",
    )
    .execute(&pool)
    .await
    .unwrap();
    probe_once(&health, &deps).await;
    assert_eq!(health.degraded(), ["gap_stats_stale"], "only a stale row");

    sqlx::query("UPDATE instrument_gap_stats SET computed_at = now()")
        .execute(&pool)
        .await
        .unwrap();
    probe_once(&health, &deps).await;
    assert!(health.degraded().is_empty());

    // The table going away is the database not answering the question.
    sqlx::query("DROP TABLE instrument_gap_stats")
        .execute(&pool)
        .await
        .unwrap();
    probe_once(&health, &deps).await;
    assert_eq!(health.degraded(), ["gap_stats"]);
}
