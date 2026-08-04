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
    // Every table with a foreign key into `strategies` must be named here —
    // Postgres refuses to truncate a referenced table otherwise, and R-BL5's
    // `strategy_active_versions` added a second referencing table. Explicit
    // rather than `CASCADE`, so adding a third table breaks this loudly
    // instead of silently wiping something nobody listed.
    sqlx::query("TRUNCATE strategy_promotions, strategy_active_versions, strategies")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

/// Like `pool()` but WITHOUT the table-wide `TRUNCATE` — `SUBMIT_TEST_URL`
/// points at the shared local `capybara-pg` container (not a disposable
/// per-run Postgres), so a promotions test must not wipe rows other tests or
/// manual runs left behind. Callers use `unique_id` + `cleanup_id` instead.
async fn pool_no_truncate() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    pool
}

/// A strategy id that can't collide with another test or a manual run:
/// `prefix` + current nanosecond timestamp.
fn unique_id(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}-{nanos}")
}

/// Deletes only `id`'s own rows (promotions first, for the FK) — never a
/// table-wide `TRUNCATE`.
async fn cleanup_id(pool: &sqlx::PgPool, id: &str) {
    sqlx::query("DELETE FROM strategy_promotions WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM strategies WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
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

/// `list_promotions`: newest-first ordering, the decoded `verdict` matches
/// what was recorded, the full `report` (including a real `violations` entry
/// in serde's externally-tagged wire shape) round-trips through jsonb
/// untouched, and an id with no attempts (or that never existed) is `[]`.
#[tokio::test]
#[ignore]
async fn list_promotions_returns_newest_first_with_correct_verdict_and_report_and_empty_for_unknown_id(
) {
    let pool = pool_no_truncate().await;
    let id = unique_id("it-promotions-list");

    let candidate = db::insert_candidate(
        &pool,
        &id,
        &serde_json::json!({"spec_version": "0.1", "id": id}),
    )
    .await
    .unwrap();
    assert_eq!(candidate.version, 1);

    let pass_report = serde_json::json!({
        "verdict": "Pass",
        "spec_id": id,
        "backtest": {"sharpe": "1.2", "max_drawdown_pct": "5", "total_return_pct": "10", "num_trades": 3},
        "violations": [],
    });
    db::record_promotion(&pool, &id, 1, &pass_report, Verdict::Pass)
        .await
        .unwrap();

    let fail_report = serde_json::json!({
        "verdict": "Fail",
        "spec_id": id,
        "backtest": {"sharpe": "0.1", "max_drawdown_pct": "30", "total_return_pct": "-2", "num_trades": 1},
        "violations": [
            {"StatedNeqRecomputed": {"metric": "RiskReward", "stated": "2.5", "recomputed": "1.37", "enforce": true}}
        ],
    });
    db::record_promotion(&pool, &id, 1, &fail_report, Verdict::Fail)
        .await
        .unwrap();

    let promotions = db::list_promotions(&pool, &id).await.unwrap();
    assert_eq!(promotions.len(), 2);
    assert_eq!(promotions[0].verdict, Verdict::Fail); // newest first
    assert_eq!(
        promotions[0].report["violations"][0]["StatedNeqRecomputed"]["metric"],
        "RiskReward"
    );
    assert_eq!(promotions[1].verdict, Verdict::Pass);

    let none = db::list_promotions(&pool, "definitely-unknown-strategy-id")
        .await
        .unwrap();
    assert!(none.is_empty());

    cleanup_id(&pool, &id).await;
}
