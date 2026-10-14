//! Integration test for BACKLOG `F-24`: `retention::apply` against a real
//! TimescaleDB. It works in a THROWAWAY database it creates and drops, so the
//! shared test database (whose fixtures are stamped 2023-2024) never carries a
//! retention policy that could drop them mid-run.
//!
//! `TIMESCALE_TEST_URL=postgres://trading:trading@localhost:5433/marketdata \
//!    cargo test -p consolidator --test retention_it -- --ignored --test-threads=1`

use chrono::{Duration, Utc};
use consolidator::insert::insert_trades;
use consolidator::retention::{self, Retention};
use consolidator::rows::TradeRow;
use rust_decimal::Decimal;
use sqlx::PgPool;

/// Create `name` beside the database in `TIMESCALE_TEST_URL`, migrate it, and
/// return (admin pool, pool on the new database).
async fn throwaway(name: &str) -> (PgPool, PgPool) {
    let url = std::env::var("TIMESCALE_TEST_URL").expect("TIMESCALE_TEST_URL");
    let admin = PgPool::connect(&url).await.expect("connect");
    sqlx::query(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
        .execute(&admin)
        .await
        .expect("drop leftover");
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await
        .expect("create");
    let (base, _) = url.rsplit_once('/').expect("a database in the URL");
    let pool = PgPool::connect(&format!("{base}/{name}"))
        .await
        .expect("connect to the throwaway database");
    consolidator::db::run_migrations(&pool)
        .await
        .expect("migrate");
    (admin, pool)
}

async fn drop_db(admin: &PgPool, pool: PgPool, name: &str) {
    pool.close().await;
    sqlx::query(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
        .execute(admin)
        .await
        .expect("drop");
}

/// The retention jobs, as (hypertable, drop_after, job_id).
async fn retention_jobs(pool: &PgPool) -> Vec<(String, String, i32)> {
    sqlx::query_as(
        "SELECT hypertable_name::text, config->>'drop_after', job_id \
         FROM timescaledb_information.jobs \
         WHERE proc_name = 'policy_retention' ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .expect("jobs")
}

fn trade(age: Duration, seq: u64) -> TradeRow {
    let ts = Utc::now() - age;
    let ns = ts.timestamp_nanos_opt().expect("ns");
    TradeRow {
        ts_event: ts,
        instrument_id: "IT.RETENTION".into(),
        source: 7,
        ts_event_ns: ns,
        ts_recv_ns: ns,
        price: Decimal::new(10025, 2),
        size: Decimal::from(10u64),
        seq: Decimal::from(seq),
        exchange: None,
        conditions: Vec::new(),
        tape: String::new(),
        bar_price: true,
        bar_volume: true,
    }
}

fn all_tables(days: i32) -> Vec<(&'static str, Retention)> {
    retention::TABLES
        .iter()
        .map(|(table, _)| (*table, Retention::Days(days)))
        .collect()
}

/// The configured tables get a retention job, bars never do, and running the
/// job drops a trade older than the bound while keeping a recent trade and an
/// old bar.
#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn old_ticks_are_dropped_and_bars_are_kept() {
    let name = "retention_it_drop";
    let (admin, pool) = throwaway(name).await;

    retention::apply(&pool, &all_tables(30))
        .await
        .expect("apply");
    let jobs = retention_jobs(&pool).await;
    let tables: Vec<&str> = jobs.iter().map(|(t, _, _)| t.as_str()).collect();
    assert_eq!(
        tables,
        ["md_crypto_mid", "md_quotes", "md_trades"],
        "{jobs:?}"
    );
    assert!(
        jobs.iter().all(|(_, after, _)| after == "30 days"),
        "{jobs:?}"
    );

    insert_trades(
        &pool,
        &[trade(Duration::days(60), 1), trade(Duration::days(1), 2)],
    )
    .await
    .expect("insert trades");
    let old_bar = Utc::now() - Duration::days(60);
    sqlx::query(
        "INSERT INTO md_bars_1m (ts_open, instrument_id, span, source, ts_open_ns, open, high, \
         low, close, volume, trade_count) VALUES ($1, 'IT.RETENTION', '1m', 7, $2, 1, 1, 1, 1, \
         1, 1)",
    )
    .bind(old_bar)
    .bind(old_bar.timestamp_nanos_opt().expect("ns"))
    .execute(&pool)
    .await
    .expect("insert bar");

    let job = jobs
        .iter()
        .find(|(t, _, _)| t == "md_trades")
        .map(|(_, _, id)| *id)
        .expect("md_trades job");
    sqlx::query("CALL run_job($1)")
        .bind(job)
        .execute(&pool)
        .await
        .expect("run the retention job");

    let seqs: Vec<Decimal> = sqlx::query_scalar(
        "SELECT seq FROM md_trades WHERE instrument_id = 'IT.RETENTION' ORDER BY seq",
    )
    .fetch_all(&pool)
    .await
    .expect("trades");
    assert_eq!(seqs, [Decimal::from(2u64)], "only the recent trade remains");
    let bars: i64 =
        sqlx::query_scalar("SELECT count(*) FROM md_bars_1m WHERE instrument_id = 'IT.RETENTION'")
            .fetch_one(&pool)
            .await
            .expect("bars");
    assert_eq!(bars, 1, "bars are never dropped");

    drop_db(&admin, pool, name).await;
}

/// Re-applying the same interval keeps the job; a new interval replaces it;
/// `Keep` removes it; a refused value leaves the current policy alone.
#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL to a running TimescaleDB"]
async fn applying_again_is_idempotent_and_follows_the_setting() {
    let name = "retention_it_idem";
    let (admin, pool) = throwaway(name).await;
    let trades = |r: Retention| vec![("md_trades", r)];

    retention::apply(&pool, &trades(Retention::Days(30)))
        .await
        .expect("apply");
    let first = retention_jobs(&pool).await;
    retention::apply(&pool, &trades(Retention::Days(30)))
        .await
        .expect("apply again");
    assert_eq!(retention_jobs(&pool).await, first, "no churn on a restart");

    retention::apply(&pool, &trades(Retention::Days(45)))
        .await
        .expect("apply 45");
    let jobs = retention_jobs(&pool).await;
    assert_eq!(jobs.len(), 1, "{jobs:?}");
    assert_eq!(jobs[0].1, "45 days");

    retention::apply(&pool, &trades(Retention::Invalid("7".into())))
        .await
        .expect("apply refused");
    assert_eq!(
        retention_jobs(&pool).await,
        jobs,
        "a refused value changes nothing"
    );

    retention::apply(&pool, &trades(Retention::Keep))
        .await
        .expect("apply keep");
    assert!(
        retention_jobs(&pool).await.is_empty(),
        "Keep removes the policy"
    );

    drop_db(&admin, pool, name).await;
}
