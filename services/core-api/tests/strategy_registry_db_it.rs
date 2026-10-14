//! Postgres-gated strategy-registry integration. Run with a throwaway
//! postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test strategy_registry_db_it -- --ignored`.

use core_api::strategy_registry::db::{self, PromotionOutcome, StrategyStatus, Verdict};
use core_api::strategy_registry::handover::{self, MarkedPosition};
use sqlx::postgres::PgPoolOptions;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    // Every table with a foreign key into `strategies` must be named here —
    // Postgres refuses to truncate a referenced table otherwise, and R-BL5's
    // `strategy_active_versions` added a second referencing table and
    // DECISIONS 22's `strategy_brief_runs` a third. Explicit
    // rather than `CASCADE`, so adding a fourth table breaks this loudly
    // instead of silently wiping something nobody listed.
    sqlx::query(
        "TRUNCATE strategy_promotions, strategy_active_versions, strategy_brief_runs, strategies",
    )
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

/// Deletes only `id`'s own rows — never a table-wide `TRUNCATE`.
///
/// Order matters: everything with a foreign key into `strategies` goes first,
/// or the final DELETE fails. R-BL5's `strategy_active_versions` is one such
/// table, so a test that leaves a pointer behind would otherwise blow up in
/// cleanup rather than in its own assertions.
/// `strategy_activation_events` has no FK (it is an append-only audit and must
/// outlive what it describes), but it is cleared here too so a rerun counts
/// only its own events.
async fn cleanup_id(pool: &sqlx::PgPool, id: &str) {
    for sql in [
        "DELETE FROM strategy_promotions WHERE id = $1",
        "DELETE FROM strategy_active_versions WHERE id = $1",
        "DELETE FROM strategy_activation_events WHERE id = $1",
        "DELETE FROM strategy_handovers WHERE from_id = $1",
        "DELETE FROM strategy_running_versions WHERE id = $1",
        "DELETE FROM strategies WHERE id = $1",
    ] {
        sqlx::query(sql).bind(id).execute(pool).await.unwrap();
    }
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
    assert_eq!(status, PromotionOutcome::Recorded(StrategyStatus::Approved));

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
    assert_eq!(
        status2,
        PromotionOutcome::Recorded(StrategyStatus::Rejected)
    );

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

// ---------------------------------------------------------------------------
// R-BL5: the active-version pointer and its audit log.
//
// These three exist because a mutation check on 2026-08-04 found nothing
// asserting the audit write, the recorded actor, or the pointer/audit
// agreement -- all three could have been silently removed.
// ---------------------------------------------------------------------------

/// Approve `version` of `id` by direct SQL. The promotion gauntlet needs seeded
/// market data this suite cannot build; what is under test here is the POINTER,
/// not how a version came to be approved.
async fn approve(pool: &sqlx::PgPool, id: &str, version: i32) {
    sqlx::query("UPDATE strategies SET status = 1 WHERE id = $1 AND version = $2")
        .bind(id)
        .bind(version)
        .execute(pool)
        .await
        .unwrap();
}

async fn events_for(pool: &sqlx::PgPool, id: &str) -> Vec<(Option<i32>, String)> {
    sqlx::query_as(
        "SELECT version, actor FROM strategy_activation_events WHERE id = $1 ORDER BY event_id",
    )
    .bind(id)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// Activation and deactivation each write ONE audit event, in the same
/// transaction as the pointer change, naming the human who did it.
///
/// The audit is not decoration. The pointer table holds only current state and
/// loses its history on the next flip, so "who started this bot, and when" is
/// otherwise unanswerable about a strategy that has already traded. A
/// deactivation records `version = NULL`, which is what distinguishes it from
/// an activation in the log.
#[tokio::test]
#[ignore]
async fn activate_and_deactivate_write_matching_audit_events_naming_the_actor() {
    let pool = pool_no_truncate().await;
    let id = unique_id("it-activate-audit");

    db::insert_candidate(
        &pool,
        &id,
        &serde_json::json!({"spec_version": "0.1", "id": id}),
    )
    .await
    .unwrap();
    approve(&pool, &id, 1).await;

    assert_eq!(
        db::activate(&pool, &id, 1, "alice").await.unwrap(),
        db::ActivationOutcome::Activated
    );
    assert_eq!(db::get_active(&pool, &id).await.unwrap(), Some(1));

    // The pointer records WHO, not just what.
    let activated_by: String =
        sqlx::query_scalar("SELECT activated_by FROM strategy_active_versions WHERE id = $1")
            .bind(&id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        activated_by, "alice",
        "the pointer must name the admin who set it, not a placeholder"
    );

    assert!(db::deactivate(&pool, &id, "bob").await.unwrap());
    assert_eq!(db::get_active(&pool, &id).await.unwrap(), None);

    assert_eq!(
        events_for(&pool, &id).await,
        vec![(Some(1), "alice".to_string()), (None, "bob".to_string()),],
        "one event per real change, in order, with NULL marking the deactivation"
    );

    cleanup_id(&pool, &id).await;
}

/// A deactivate that removed nothing writes NO event.
///
/// Deactivate is idempotent by design, so it is safe to call twice — but the
/// audit log must record what HAPPENED, not what was attempted. An event per
/// call would fill the log with deactivations of things that were never
/// active, which is precisely the noise that makes an audit trail stop being
/// read.
#[tokio::test]
#[ignore]
async fn a_no_op_deactivate_writes_no_audit_event() {
    let pool = pool_no_truncate().await;
    let id = unique_id("it-deactivate-noop");

    db::insert_candidate(
        &pool,
        &id,
        &serde_json::json!({"spec_version": "0.1", "id": id}),
    )
    .await
    .unwrap();

    // Never activated: there is nothing to remove.
    assert!(
        !db::deactivate(&pool, &id, "alice").await.unwrap(),
        "deactivating an inactive strategy reports that nothing was removed"
    );
    assert!(
        events_for(&pool, &id).await.is_empty(),
        "a no-op deactivate must not be recorded as if it did something"
    );

    // And after a real activate/deactivate pair, a THIRD call adds nothing.
    approve(&pool, &id, 1).await;
    db::activate(&pool, &id, 1, "alice").await.unwrap();
    assert!(db::deactivate(&pool, &id, "alice").await.unwrap());
    assert!(!db::deactivate(&pool, &id, "alice").await.unwrap());
    assert_eq!(
        events_for(&pool, &id).await.len(),
        2,
        "the repeated deactivate is a no-op and must not be logged"
    );

    cleanup_id(&pool, &id).await;
}

// ---------------------------------------------------------------------------
// R-BL5 slice 4: handovers. The trap these guard is that restart is NOT
// handover -- pod evictions, crashes and ordinary deploys all restart the
// process, and re-basing on each would inflate the old version's attributed
// P&L without bound, silently.
// ---------------------------------------------------------------------------

async fn handover_rows(pool: &sqlx::PgPool, id: &str) -> Vec<(Option<i32>, i32, String, String)> {
    sqlx::query_as(
        "SELECT from_version, to_version, qty::text, mark_px::text
         FROM strategy_handovers WHERE from_id = $1 ORDER BY handover_id",
    )
    .bind(id)
    .fetch_all(pool)
    .await
    .unwrap()
}

fn mark(instrument: &str, qty: &str, px: &str) -> MarkedPosition {
    MarkedPosition {
        instrument_id: instrument.into(),
        qty: qty.parse().unwrap(),
        mark_px: px.parse().unwrap(),
    }
}

/// **THE trap, end to end.** Reporting the SAME version repeatedly — which is
/// what every restart, eviction and deploy does — must emit no handover at all,
/// no matter how many times it happens or what the strategy holds.
#[tokio::test]
#[ignore]
async fn repeated_reports_of_the_same_version_never_emit_a_handover() {
    let pool = pool_no_truncate().await;
    let id = unique_id("it-handover-restart");
    let marks = vec![mark("BTC-USD.X", "0.5", "65000")];

    for _ in 0..4 {
        let written = handover::record_running_version(&pool, &id, 3, 1_000, &marks)
            .await
            .unwrap();
        assert_eq!(
            written, 0,
            "a restart at the same version is not a handover"
        );
    }
    assert!(handover_rows(&pool, &id).await.is_empty());

    cleanup_id(&pool, &id).await;
}

/// A real version change emits one row per non-zero position, carrying the
/// signed qty and the mark. The FIRST report ever seen is not a handover —
/// there is no old version to transfer from.
#[tokio::test]
#[ignore]
async fn a_version_change_emits_one_handover_per_position_with_signed_qty() {
    let pool = pool_no_truncate().await;
    let id = unique_id("it-handover-change");

    // First boot: establishes the baseline, emits nothing.
    let written = handover::record_running_version(
        &pool,
        &id,
        2,
        1_000,
        &[mark("BTC-USD.X", "0.5", "60000")],
    )
    .await
    .unwrap();
    assert_eq!(written, 0, "the first ever report has nothing to hand over");

    // Flip to v3 holding one long and one short, plus a flat instrument that
    // must NOT produce a row.
    let written = handover::record_running_version(
        &pool,
        &id,
        3,
        2_000,
        &[
            mark("BTC-USD.X", "0.5", "65000"),
            mark("AAPL.US", "-10", "212.5"),
            mark("SPY.US", "0", "500"),
        ],
    )
    .await
    .unwrap();
    assert_eq!(written, 2, "a flat instrument transfers nothing");

    let rows = handover_rows(&pool, &id).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].0, Some(2), "from_version");
    assert_eq!(rows[0].1, 3, "to_version");
    assert_eq!(rows[0].2, "0.5", "the long keeps its positive sign");
    assert_eq!(rows[0].3, "65000");
    assert_eq!(
        rows[1].2, "-10",
        "the SHORT keeps its negative sign -- this is what decides which side of the transfer closes"
    );

    // And the running version advanced, so the NEXT restart at v3 is quiet.
    let written = handover::record_running_version(&pool, &id, 3, 3_000, &[])
        .await
        .unwrap();
    assert_eq!(written, 0);

    cleanup_id(&pool, &id).await;
}

/// The report is idempotent: replaying the identical call (which the bot does
/// after a failed attempt) does not emit a second handover.
#[tokio::test]
#[ignore]
async fn replaying_the_same_report_does_not_double_the_handover() {
    let pool = pool_no_truncate().await;
    let id = unique_id("it-handover-idempotent");
    let marks = vec![mark("BTC-USD.X", "1", "100")];

    handover::record_running_version(&pool, &id, 1, 1_000, &marks)
        .await
        .unwrap();
    let first = handover::record_running_version(&pool, &id, 2, 2_000, &marks)
        .await
        .unwrap();
    let replay = handover::record_running_version(&pool, &id, 2, 2_000, &marks)
        .await
        .unwrap();

    assert_eq!(first, 1);
    assert_eq!(replay, 0, "a retry of the same report must be a no-op");
    assert_eq!(handover_rows(&pool, &id).await.len(), 1);

    cleanup_id(&pool, &id).await;
}

/// Under concurrent activations of the same id, the pointer and the audit log
/// never disagree: whatever version the pointer ends on is the version named by
/// the NEWEST event. The log is what an operator would trust when
/// reconstructing what a bot was running when it traded, so it must not be able
/// to contradict the pointer.
///
/// **What this does NOT prove, verified by mutation on 2026-08-04.** Removing
/// the advisory lock from `activate`, or moving the pointer write outside the
/// audit transaction, both leave this test green — Postgres's own row-level
/// lock on `ON CONFLICT DO UPDATE` already serializes same-id writers, so the
/// agreement property survives either change. The advisory lock earns its place
/// against a DIFFERENT race: `activate` reads `strategies.status` and then
/// writes, and `record_promotion` can flip that status in between. That path
/// has no deterministic test — it needs a pause injected between the read and
/// the write — and is instead closed by `record_promotion` taking the same
/// lock. See its doc comment.
#[tokio::test]
#[ignore]
async fn concurrent_activations_leave_the_pointer_agreeing_with_the_newest_event() {
    let pool = pool_no_truncate().await;
    let id = unique_id("it-activate-race");

    // Three approved versions of one strategy.
    for _ in 0..3 {
        db::insert_candidate(
            &pool,
            &id,
            &serde_json::json!({"spec_version": "0.1", "id": id}),
        )
        .await
        .unwrap();
    }
    for v in 1..=3 {
        approve(&pool, &id, v).await;
    }

    let mut handles = Vec::new();
    for v in 1..=3 {
        let pool = pool.clone();
        let id = id.clone();
        handles.push(tokio::spawn(async move {
            db::activate(&pool, &id, v, &format!("admin{v}")).await
        }));
    }
    for h in handles {
        assert_eq!(h.await.unwrap().unwrap(), db::ActivationOutcome::Activated);
    }

    let events = events_for(&pool, &id).await;
    assert_eq!(events.len(), 3, "every activation is recorded exactly once");

    let pointer = db::get_active(&pool, &id).await.unwrap();
    let newest = events.last().unwrap().0;
    assert_eq!(
        pointer, newest,
        "the pointer must agree with the newest audit event, whatever order they raced in"
    );

    cleanup_id(&pool, &id).await;
}

// --- #86: the kill switch's state outlives the process ---

use core_api::strategy_registry::risk_state;
use rust_decimal::Decimal;

/// #86. Peak equity lived only in bot-runtime's memory, so every restart
/// re-seeded it at the CURRENT equity: after a drawdown, the next halt needed a
/// fresh full drawdown from the bottom. The stored peak only ever rises, and is
/// per version -- a newly activated version starts fresh, as its backtest did.
#[tokio::test]
#[ignore]
async fn the_stored_peak_only_rises_and_is_scoped_to_the_version() {
    let pool = pool_no_truncate().await;
    let id = unique_id("risk-peak");

    assert_eq!(risk_state::get(&pool, &id, 3).await.unwrap(), None);

    risk_state::record_peak(&pool, &id, 3, Decimal::from(100_000))
        .await
        .unwrap();
    risk_state::record_peak(&pool, &id, 3, Decimal::from(85_000))
        .await
        .unwrap();
    let s = risk_state::get(&pool, &id, 3).await.unwrap().unwrap();
    assert_eq!(
        s.peak_equity,
        Some(Decimal::from(100_000)),
        "a lower reading never lowers the peak"
    );
    assert_eq!(s.halted_at_ns, None);

    risk_state::record_peak(&pool, &id, 3, Decimal::from(101_000))
        .await
        .unwrap();
    assert_eq!(
        risk_state::get(&pool, &id, 3)
            .await
            .unwrap()
            .unwrap()
            .peak_equity,
        Some(Decimal::from(101_000))
    );

    assert_eq!(
        risk_state::get(&pool, &id, 4).await.unwrap(),
        None,
        "another version starts fresh"
    );
}

/// A halt is recorded once, keeps its first timestamp and reason, and does not
/// lose the peak.
#[tokio::test]
#[ignore]
async fn a_halt_is_recorded_once_and_keeps_the_peak() {
    let pool = pool_no_truncate().await;
    let id = unique_id("risk-halt");

    risk_state::record_peak(&pool, &id, 1, Decimal::from(100_000))
        .await
        .unwrap();
    risk_state::record_halt(&pool, &id, 1, 111, "max_drawdown")
        .await
        .unwrap();
    risk_state::record_halt(&pool, &id, 1, 222, "daily_loss")
        .await
        .unwrap();

    let s = risk_state::get(&pool, &id, 1).await.unwrap().unwrap();
    assert_eq!(s.halted_at_ns, Some(111));
    assert_eq!(s.halt_reason.as_deref(), Some("max_drawdown"));
    assert_eq!(s.peak_equity, Some(Decimal::from(100_000)));

    // A halt before any peak was stored still records.
    let other = unique_id("risk-halt-first");
    risk_state::record_halt(&pool, &other, 1, 5, "daily_loss")
        .await
        .unwrap();
    assert_eq!(
        risk_state::get(&pool, &other, 1)
            .await
            .unwrap()
            .unwrap()
            .halted_at_ns,
        Some(5)
    );
}

/// #97, at the layer that holds the lock. The handler's early check can be
/// raced -- an admin activates while the promotion's backtest runs -- so
/// `record_promotion` must refuse on its own, write nothing, and leave the
/// active version approved. A different, inactive version of the same id is
/// still gated normally.
#[tokio::test]
#[ignore]
async fn record_promotion_refuses_the_active_version_and_writes_nothing() {
    let pool = pool_no_truncate().await;
    let id = unique_id("it-i97");
    for _ in 0..2 {
        db::insert_candidate(
            &pool,
            &id,
            &serde_json::json!({"spec_version": "0.1", "id": id}),
        )
        .await
        .unwrap();
    }
    approve(&pool, &id, 1).await;
    approve(&pool, &id, 2).await;
    assert_eq!(
        db::activate(&pool, &id, 1, "alice").await.unwrap(),
        db::ActivationOutcome::Activated
    );

    let fail_report = serde_json::json!({"verdict": "Fail", "spec_id": id});
    assert_eq!(
        db::record_promotion(&pool, &id, 1, &fail_report, Verdict::Fail)
            .await
            .unwrap(),
        PromotionOutcome::VersionIsActive
    );
    let versions = db::get_by_id(&pool, &id).await.unwrap();
    let v1 = versions.iter().find(|r| r.version == 1).unwrap();
    assert_eq!(v1.status, StrategyStatus::Approved);
    assert!(db::list_promotions(&pool, &id).await.unwrap().is_empty());
    assert_eq!(db::get_active(&pool, &id).await.unwrap(), Some(1));

    // The inactive sibling is not frozen.
    assert_eq!(
        db::record_promotion(&pool, &id, 2, &fail_report, Verdict::Fail)
            .await
            .unwrap(),
        PromotionOutcome::Recorded(StrategyStatus::Rejected)
    );

    cleanup_id(&pool, &id).await;
}
