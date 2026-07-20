//! Postgres-gated strategy-registry integration. Run with a throwaway
//! postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test strategy_registry_db_it -- --ignored`.

use core_api::strategy_registry::db::{self, StrategyStatus, Verdict};
use sqlx::postgres::PgPoolOptions;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    sqlx::query("TRUNCATE strategy_promotions, strategies")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

#[tokio::test]
#[ignore]
async fn insert_candidate_then_promotions_transition_status_and_a_reregister_bumps_version() {
    let pool = pool().await;
    let spec = serde_json::json!({"spec_version": "0.1", "id": "it-strategy"});

    let candidate = db::insert_candidate(&pool, "it-strategy", &spec)
        .await
        .unwrap();
    assert_eq!(candidate.version, 1);
    assert_eq!(candidate.status, StrategyStatus::Candidate);

    // a Pass promotion approves it
    let pass_report = serde_json::json!({"verdict": "Pass", "spec_id": "it-strategy"});
    let status = db::record_promotion(&pool, "it-strategy", 1, &pass_report, Verdict::Pass)
        .await
        .unwrap();
    assert_eq!(status, StrategyStatus::Approved);

    // re-register bumps the version rather than overwriting
    let candidate2 = db::insert_candidate(&pool, "it-strategy", &spec)
        .await
        .unwrap();
    assert_eq!(candidate2.version, 2);
    assert_eq!(candidate2.status, StrategyStatus::Candidate);

    // a Fail promotion on the new version rejects it, independent of v1
    let fail_report = serde_json::json!({"verdict": "Fail", "spec_id": "it-strategy"});
    let status2 = db::record_promotion(&pool, "it-strategy", 2, &fail_report, Verdict::Fail)
        .await
        .unwrap();
    assert_eq!(status2, StrategyStatus::Rejected);

    let approved = db::list_by_status(&pool, StrategyStatus::Approved)
        .await
        .unwrap();
    assert_eq!(approved.len(), 1);
    assert_eq!(approved[0].version, 1);

    let rejected = db::list_by_status(&pool, StrategyStatus::Rejected)
        .await
        .unwrap();
    assert_eq!(rejected.len(), 1);
    assert_eq!(rejected[0].version, 2);

    let versions = db::get_by_id(&pool, "it-strategy").await.unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0].version, 2); // newest first
    assert_eq!(versions[1].version, 1);
}
