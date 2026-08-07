//! R-BL6 drift detection against a real Postgres.
//!
//! The pure classification is unit-tested next to `classify`. What only a
//! database can show is the ENUMERATION side, and that is where the defect
//! actually lives: the query must walk the POINTER, not the heartbeats, or a
//! strategy that never beat is silently absent from its own alarm.
//!
//! Run with a throwaway postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test heartbeat_db_it -- --ignored --test-threads=1`.

use core_api::strategy_registry::heartbeat::{drifted, record_beat, DriftKind};
use sqlx::postgres::PgPoolOptions;

const STALE: i64 = 180;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    pool
}

fn uid(prefix: &str) -> String {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}-{n}")
}

/// Seed a strategy with an active pointer at `version`.
async fn seed_active(pool: &sqlx::PgPool, id: &str, version: i32) {
    sqlx::query("INSERT INTO strategies (id, version, spec, status) VALUES ($1, $2, $3, 1)")
        .bind(id)
        .bind(version)
        .bind(serde_json::json!({"spec_version": "0.1", "id": id}))
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO strategy_active_versions (id, version, activated_by) VALUES ($1, $2, 'it')",
    )
    .bind(id)
    .bind(version)
    .execute(pool)
    .await
    .unwrap();
}

async fn cleanup(pool: &sqlx::PgPool, id: &str) {
    for q in [
        "DELETE FROM strategy_heartbeats WHERE strategy_id = $1",
        "DELETE FROM strategy_active_versions WHERE id = $1",
        "DELETE FROM strategies WHERE id = $1",
    ] {
        sqlx::query(q).bind(id).execute(pool).await.unwrap();
    }
}

/// The defect R-BL6 exists to close: active in the registry, never deployed,
/// and nothing notices. The strategy has no heartbeat row at all, so a query
/// that enumerated heartbeats would return nothing and the alarm would be
/// silent about the very case it was built for.
#[tokio::test]
#[ignore]
async fn an_active_strategy_that_never_beat_is_reported_as_never_deployed() {
    let pool = pool().await;
    let id = uid("it-hb-never");
    seed_active(&pool, &id, 1).await;

    let rows = drifted(&pool, STALE).await.unwrap();
    let d = rows
        .iter()
        .find(|d| d.strategy_id == id)
        .expect("a never-deployed active strategy must appear in the drift list");
    assert_eq!(d.kind, DriftKind::NeverDeployed);
    assert_eq!(d.active_version, 1);
    assert_eq!(d.reported_version, None);
    assert_eq!(d.last_beat_age_secs, None);

    cleanup(&pool, &id).await;
}

/// A pod beating the version the pointer selects is healthy and must NOT be
/// reported. An alarm that fires on a correctly running bot is how a drift
/// alarm stops being trusted.
#[tokio::test]
#[ignore]
async fn a_matching_fresh_beat_is_absent_from_the_drift_list() {
    let pool = pool().await;
    let id = uid("it-hb-ok");
    seed_active(&pool, &id, 2).await;
    record_beat(&pool, &id, Some(2), 1).await.unwrap();

    let rows = drifted(&pool, STALE).await.unwrap();
    assert!(
        !rows.iter().any(|d| d.strategy_id == id),
        "a confirmed-running strategy must not be flagged: {rows:?}"
    );

    cleanup(&pool, &id).await;
}

/// A strategy with NO active pointer is not supposed to be running anything, so
/// its silence is correct and must never raise an alarm. This is the guard
/// against the alarm firing on every idle strategy.
#[tokio::test]
#[ignore]
async fn a_strategy_with_no_active_version_is_never_drift() {
    let pool = pool().await;
    let id = uid("it-hb-inactive");
    sqlx::query("INSERT INTO strategies (id, version, spec, status) VALUES ($1, 1, $2, 1)")
        .bind(&id)
        .bind(serde_json::json!({"spec_version": "0.1", "id": id}))
        .execute(&pool)
        .await
        .unwrap();

    let rows = drifted(&pool, STALE).await.unwrap();
    assert!(!rows.iter().any(|d| d.strategy_id == id));

    sqlx::query("DELETE FROM strategies WHERE id = $1")
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
}

/// Beats that arrived and then stopped — the died-pod case a never-deployed
/// check alone would miss. Staleness is measured against the SERVER's receipt
/// time, so this back-dates `received_at` rather than the bot-supplied `ts_ns`:
/// a pod with a frozen clock must not be able to report itself fresh.
#[tokio::test]
#[ignore]
async fn beats_that_stopped_are_reported_as_stale() {
    let pool = pool().await;
    let id = uid("it-hb-dead");
    seed_active(&pool, &id, 1).await;
    record_beat(&pool, &id, Some(1), 1).await.unwrap();

    sqlx::query(
        "UPDATE strategy_heartbeats SET received_at = now() - interval '1 hour'
         WHERE strategy_id = $1",
    )
    .bind(&id)
    .execute(&pool)
    .await
    .unwrap();

    let rows = drifted(&pool, STALE).await.unwrap();
    let d = rows.iter().find(|d| d.strategy_id == id).expect("flagged");
    assert_eq!(d.kind, DriftKind::Stale);
    assert!(
        d.last_beat_age_secs.unwrap() > STALE,
        "age {:?} must exceed the threshold",
        d.last_beat_age_secs
    );

    cleanup(&pool, &id).await;
}

/// A fresh beat on the wrong version: the pod is alive but running something
/// the pointer does not select — an activation it failed to pick up.
#[tokio::test]
#[ignore]
async fn a_fresh_beat_on_the_wrong_version_is_reported() {
    let pool = pool().await;
    let id = uid("it-hb-wrong");
    seed_active(&pool, &id, 5).await;
    record_beat(&pool, &id, Some(4), 1).await.unwrap();

    let rows = drifted(&pool, STALE).await.unwrap();
    let d = rows.iter().find(|d| d.strategy_id == id).expect("flagged");
    assert_eq!(d.kind, DriftKind::WrongVersion);
    assert_eq!(d.reported_version, Some(4));
    assert_eq!(d.active_version, 5);

    cleanup(&pool, &id).await;
}

/// The beat is an upsert: one row per strategy, latest wins. A growing log
/// would cost storage for a signal whose only question is "how old is the
/// newest one".
#[tokio::test]
#[ignore]
async fn repeated_beats_upsert_rather_than_accumulate() {
    let pool = pool().await;
    let id = uid("it-hb-upsert");
    seed_active(&pool, &id, 1).await;

    record_beat(&pool, &id, Some(1), 100).await.unwrap();
    record_beat(&pool, &id, Some(1), 200).await.unwrap();
    record_beat(&pool, &id, Some(1), 300).await.unwrap();

    let (n, ts): (i64, i64) = sqlx::query_as(
        "SELECT count(*)::bigint, max(ts_ns) FROM strategy_heartbeats WHERE strategy_id = $1",
    )
    .bind(&id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(n, 1, "one row per strategy");
    assert_eq!(ts, 300, "the newest beat wins");

    cleanup(&pool, &id).await;
}
