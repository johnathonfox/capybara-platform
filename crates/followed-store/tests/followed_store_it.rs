//! Postgres-gated: the history loader's claims and transitions on a real
//! `followed_equities` (#257). Run with a throwaway postgres and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p followed-store -- --ignored --test-threads=1`.
//!
//! The table is created from core-api's own migrations 0026 and 0027, so the
//! test cannot drift from the schema it exercises. Both are `IF NOT EXISTS`,
//! so it does not matter whether core-api's migrations ran here first.
use std::time::Duration;

use sqlx::postgres::PgPoolOptions;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&url)
        .await
        .unwrap();
    for ddl in [
        include_str!("../../../services/core-api/migrations/0026_followed_equities.sql"),
        include_str!("../../../services/core-api/migrations/0027_followed_history_state.sql"),
    ] {
        sqlx::raw_sql(ddl).execute(&pool).await.unwrap();
    }
    sqlx::query("DELETE FROM followed_equities")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

/// Followed `minutes_ago` minutes ago, so the order is fixed.
async fn follow(pool: &sqlx::PgPool, id: &str, minutes_ago: i64) {
    sqlx::query(
        "INSERT INTO followed_equities (instrument_id, followed_by, reason, followed_at) \
         VALUES ($1, 'it', 'operator', now() - $2::bigint * interval '1 minute')",
    )
    .bind(id)
    .bind(minutes_ago)
    .execute(pool)
    .await
    .unwrap();
}

async fn state(pool: &sqlx::PgPool, id: &str) -> (String, i32) {
    sqlx::query_as(
        "SELECT history_state, history_failures FROM followed_equities WHERE instrument_id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

const HOUR: Duration = Duration::from_secs(3600);

#[tokio::test]
#[ignore]
async fn a_claim_takes_the_oldest_missing_up_to_its_bound_and_never_twice() {
    let pool = pool().await;
    follow(&pool, "NVDA.US", 30).await;
    follow(&pool, "TSLA.US", 20).await;
    follow(&pool, "AMD.US", 10).await;

    let first = followed_store::claim_missing(&pool, 2, HOUR).await.unwrap();
    assert_eq!(
        first,
        ["NVDA.US", "TSLA.US"],
        "oldest follow first, at most 2"
    );
    assert_eq!(state(&pool, "NVDA.US").await.0, "loading");
    assert_eq!(state(&pool, "AMD.US").await.0, "none");

    // A fresh claim is not taken again; only what is still missing is.
    let second = followed_store::claim_missing(&pool, 5, HOUR).await.unwrap();
    assert_eq!(second, ["AMD.US"]);
    assert!(followed_store::claim_missing(&pool, 5, HOUR)
        .await
        .unwrap()
        .is_empty());

    assert_eq!(
        followed_store::followed_ids(&pool).await.unwrap(),
        ["NVDA.US", "TSLA.US", "AMD.US"]
    );
}

/// A run that died mid-load left `loading` behind; once the claim is older
/// than the loader's deadline, the next run takes it again.
#[tokio::test]
#[ignore]
async fn a_stale_claim_is_taken_again() {
    let pool = pool().await;
    follow(&pool, "NVDA.US", 30).await;
    assert_eq!(
        followed_store::claim_missing(&pool, 5, HOUR).await.unwrap(),
        ["NVDA.US"]
    );
    sqlx::query(
        "UPDATE followed_equities SET history_state_at = now() - interval '2 hours' \
         WHERE instrument_id = 'NVDA.US'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        followed_store::claim_missing(&pool, 5, HOUR).await.unwrap(),
        ["NVDA.US"],
        "older than the deadline"
    );
    assert!(
        followed_store::claim_missing(&pool, 5, 3 * HOUR)
            .await
            .unwrap()
            .is_empty(),
        "just re-claimed: fresh again"
    );
}

#[tokio::test]
#[ignore]
async fn a_load_ends_loaded_or_back_to_none_with_the_failure_counted() {
    let pool = pool().await;
    follow(&pool, "NVDA.US", 30).await;
    follow(&pool, "TSLA.US", 20).await;
    followed_store::claim_missing(&pool, 5, HOUR).await.unwrap();

    assert!(followed_store::mark_loaded(&pool, "NVDA.US").await.unwrap());
    assert_eq!(state(&pool, "NVDA.US").await, ("loaded".into(), 0));
    assert!(followed_store::mark_failed(&pool, "TSLA.US").await.unwrap());
    assert_eq!(state(&pool, "TSLA.US").await, ("none".into(), 1));

    // Only a `loading` row moves: a loaded one is not claimed or failed, and
    // the failed one is retried.
    assert!(!followed_store::mark_failed(&pool, "NVDA.US").await.unwrap());
    assert_eq!(state(&pool, "NVDA.US").await, ("loaded".into(), 0));
    assert_eq!(
        followed_store::claim_missing(&pool, 5, HOUR).await.unwrap(),
        ["TSLA.US"]
    );
    // Unfollowed mid-load: nothing to mark.
    sqlx::query("DELETE FROM followed_equities WHERE instrument_id = 'TSLA.US'")
        .execute(&pool)
        .await
        .unwrap();
    assert!(!followed_store::mark_loaded(&pool, "TSLA.US").await.unwrap());
}

/// Two loaders at once (a run started by hand beside the scheduled one)
/// split the work: no equity is claimed by both.
#[tokio::test]
#[ignore]
async fn concurrent_claims_never_take_the_same_equity() {
    let pool = pool().await;
    let names: Vec<String> = (0..12)
        .map(|i| {
            format!(
                "{}.US",
                ["A", "B", "C", "D", "E", "F", "G", "H", "J", "K", "L", "M"][i]
            )
        })
        .collect();
    for (i, id) in names.iter().enumerate() {
        follow(&pool, id, 100 - i as i64).await;
    }
    let (a, b) = tokio::join!(
        followed_store::claim_missing(&pool, 8, HOUR),
        followed_store::claim_missing(&pool, 8, HOUR),
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert!(a.iter().all(|id| !b.contains(id)), "{a:?} / {b:?}");
    let mut all = [a, b].concat();
    all.sort();
    let mut want = names.clone();
    want.sort();
    assert_eq!(all, want, "every missing equity claimed exactly once");
}
