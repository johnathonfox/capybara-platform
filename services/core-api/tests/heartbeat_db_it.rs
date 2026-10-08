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

use core_api::strategy_registry::heartbeat::{drifted, fleet, record_beat, DriftKind};
use core_api::strategy_registry::risk_state::record_halt;
use sqlx::postgres::PgPoolOptions;

const STALE: i64 = 180;
const GRACE: i64 = 120;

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
    // Backdated deliberately. The drift alarm ignores an activation younger
    // than `GRACE` (a healthy activation is unconfirmed for ~59s while
    // `strategy-controller` polls and the pod warms), so an activation stamped
    // `now()` would suppress every assertion in this file — each test would
    // pass while testing nothing. `activated_at` is the clock the grace window
    // reads, so it is set explicitly here rather than left to its default.
    sqlx::query(
        "INSERT INTO strategy_active_versions (id, version, activated_by, activated_at)
         VALUES ($1, $2, 'it', now() - interval '1 day')",
    )
    .bind(id)
    .bind(version)
    .execute(pool)
    .await
    .unwrap();
}

/// Seed an activation that happened just now, for the grace-window case.
async fn seed_active_just_now(pool: &sqlx::PgPool, id: &str, version: i32) {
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
        // No FK on either: without these, a halt or an activation event
        // leaks into the shared test database.
        "DELETE FROM strategy_risk_state WHERE strategy_id = $1",
        "DELETE FROM strategy_activation_events WHERE id = $1",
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

    let rows = drifted(&pool, STALE, GRACE).await.unwrap();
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

    let rows = drifted(&pool, STALE, GRACE).await.unwrap();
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

    let rows = drifted(&pool, STALE, GRACE).await.unwrap();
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

    let rows = drifted(&pool, STALE, GRACE).await.unwrap();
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

    let rows = drifted(&pool, STALE, GRACE).await.unwrap();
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

/// The regression: a pointer that moved seconds ago is not yet evidence of
/// anything. `strategy-controller` polls every 30s, so a healthy activation is
/// unconfirmed for roughly a minute — measured at 59s for
/// `btc-1h-mean-reversion` v96 on 2026-09-03, which this alarm reported as
/// `never_deployed` the whole time.
///
/// Deliberately an end-to-end DB test and not only a `classify` unit test: the
/// window is driven by `activated_at`, and the unit tests cannot catch the
/// query forgetting to select it.
#[tokio::test]
#[ignore]
async fn a_just_activated_strategy_is_not_yet_reported_as_drift() {
    let pool = pool().await;
    let id = uid("it-hb-grace");
    seed_active_just_now(&pool, &id, 1).await;

    let rows = drifted(&pool, STALE, GRACE).await.unwrap();
    assert!(
        !rows.iter().any(|d| d.strategy_id == id),
        "an activation seconds old must not be reported as drift; the controller \
         has not had a reconcile tick yet"
    );

    // ...and the suppression is the WINDOW, not the strategy. Age the
    // activation past the grace and the same row must alarm. Without this half,
    // a bug that dropped the strategy from the query entirely — the exact
    // defect R-BL6 exists to catch — would satisfy the assertion above.
    //
    // Aged through `activated_at` rather than by passing `grace = 0`: the
    // boundary is inclusive on the healthy side, so a row stamped `now()` is
    // `age == 0` and `0 <= 0` still suppresses. That is correct behaviour, and
    // testing it with a zero grace would assert against the boundary the unit
    // tests deliberately fix.
    sqlx::query("UPDATE strategy_active_versions SET activated_at = now() - interval '1 hour' WHERE id = $1")
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
    let rows = drifted(&pool, STALE, GRACE).await.unwrap();
    let d = rows
        .iter()
        .find(|d| d.strategy_id == id)
        .expect("once grace has expired, an unconfirmed activation is drift");
    assert_eq!(d.kind, DriftKind::NeverDeployed);

    cleanup(&pool, &id).await;
}

// ---- gap #31: the fleet view -------------------------------------------

#[tokio::test]
#[ignore]
async fn the_fleet_lists_an_active_strategy_that_never_beat() {
    let pool = pool().await;
    let id = uid("it-fleet-never");
    seed_active(&pool, &id, 4).await;

    let f = fleet(&pool, STALE, GRACE).await.unwrap();
    let row = f
        .active
        .iter()
        .find(|r| r.strategy_id == id)
        .expect("listed");
    assert_eq!(row.liveness, "never_deployed");
    assert_eq!(row.active_version, 4);
    assert_eq!(row.activated_by, "it");
    assert_eq!(row.last_beat_age_secs, None);
    assert!(row.activation_age_secs >= 86_000);
    assert!(f.unactivated_running.iter().all(|r| r.strategy_id != id));

    cleanup(&pool, &id).await;
}

#[tokio::test]
#[ignore]
async fn the_fleet_reads_running_and_starting() {
    let pool = pool().await;
    let ok = uid("it-fleet-ok");
    seed_active(&pool, &ok, 2).await;
    record_beat(&pool, &ok, Some(2), 1).await.unwrap();
    let fresh = uid("it-fleet-fresh");
    seed_active_just_now(&pool, &fresh, 1).await;

    let f = fleet(&pool, STALE, GRACE).await.unwrap();
    let by = |id: &str| {
        f.active
            .iter()
            .find(|r| r.strategy_id == id)
            .unwrap()
            .clone()
    };
    assert_eq!(by(&ok).liveness, "running");
    assert_eq!(by(&ok).reported_version, Some(2));
    assert_eq!(by(&fresh).liveness, "starting");

    cleanup(&pool, &ok).await;
    cleanup(&pool, &fresh).await;
}

/// The halt shown is the ACTIVE version's; one on another version is not.
#[tokio::test]
#[ignore]
async fn a_halt_on_the_active_version_is_shown_and_one_on_another_is_not() {
    let pool = pool().await;
    let halted = uid("it-fleet-halt");
    seed_active(&pool, &halted, 3).await;
    record_halt(&pool, &halted, 3, 42, "daily loss kill")
        .await
        .unwrap();
    let old_halt = uid("it-fleet-oldhalt");
    seed_active(&pool, &old_halt, 3).await;
    record_halt(&pool, &old_halt, 2, 42, "an older version")
        .await
        .unwrap();

    let f = fleet(&pool, STALE, GRACE).await.unwrap();
    let by = |id: &str| {
        f.active
            .iter()
            .find(|r| r.strategy_id == id)
            .unwrap()
            .clone()
    };
    assert_eq!(by(&halted).halted_at_ns, Some(42));
    assert_eq!(by(&halted).halt_reason.as_deref(), Some("daily loss kill"));
    assert_eq!(by(&old_halt).halted_at_ns, None);

    cleanup(&pool, &halted).await;
    cleanup(&pool, &old_halt).await;
}

/// A bot ends only once it observes the pointer move, so "deactivated" is
/// not "stopped": a fresh beat with a version and no pointer is listed. An
/// idle or a stale beat with no pointer is not.
#[tokio::test]
#[ignore]
async fn a_bot_still_running_without_a_pointer_is_listed() {
    let pool = pool().await;
    let running = uid("it-fleet-orphan");
    record_beat(&pool, &running, Some(5), 1).await.unwrap();
    sqlx::query(
        "INSERT INTO strategy_activation_events (id, version, actor) VALUES ($1, NULL, 'it')",
    )
    .bind(&running)
    .execute(&pool)
    .await
    .unwrap();
    let idle = uid("it-fleet-idle");
    record_beat(&pool, &idle, None, 1).await.unwrap();
    let stale = uid("it-fleet-stale");
    record_beat(&pool, &stale, Some(1), 1).await.unwrap();
    sqlx::query(
        "UPDATE strategy_heartbeats SET received_at = now() - interval '1 hour' WHERE strategy_id = $1",
    )
    .bind(&stale)
    .execute(&pool)
    .await
    .unwrap();

    let f = fleet(&pool, STALE, GRACE).await.unwrap();
    let row = f
        .unactivated_running
        .iter()
        .find(|r| r.strategy_id == running)
        .expect("listed");
    assert_eq!(row.reported_version, 5);
    assert_eq!(row.state, "stopping", "just deactivated");
    assert!(f.unactivated_running.iter().all(|r| r.strategy_id != idle));
    assert!(f.unactivated_running.iter().all(|r| r.strategy_id != stale));
    assert!(f.active.iter().all(|r| r.strategy_id != running));

    for id in [&running, &idle, &stale] {
        cleanup(&pool, id).await;
    }
}
