//! `GET /system/order-path` (gap #45): is the backstop running, and are
//! broker order updates reaching the order ledger?
//!
//! Two questions an operator could not answer from the UI:
//! - **Reconcile**: the loop that recovers fills the broker stream missed and
//!   re-arms protection. From its in-process beat (`reconcile::beat`), so it
//!   describes THIS core-api instance (prod runs two replicas).
//! - **Broker updates**: whether the newest submitted order has an update in
//!   `oms_order_events`, from the stream (`stream:` keys) or from reconcile's
//!   synthetics (`recon:` keys). Both reach the ledger only through the OMS
//!   consume loop, so "neither arrived while reconcile runs" points at that
//!   path, not at the broker. core-api cannot read feed-handlers' flags; this
//!   is inferred from what it recorded.
//!
//! Mounted regardless of arming, beside `/capabilities`. No vendor call. A
//! failed read is a 500, never a green default.

use std::sync::Arc;
use std::time::Duration;

use axum::{extract::State, http::StatusCode, response::IntoResponse, routing::get, Json, Router};
use serde::Serialize;
use sqlx::{PgPool, Row};

use crate::reconcile::beat::{PassRecord, ReconcileBeat};

/// The reconcile loop's beat and interval, `None` when it does not run here.
pub type ReconcileHandle = Option<(Arc<ReconcileBeat>, Duration)>;

#[derive(Clone)]
pub struct OrderPathState {
    pub pool: PgPool,
    pub reconcile: ReconcileHandle,
    /// A pass older than this is a stalled loop.
    pub stale_after_secs: i64,
    /// A submitted order this young may simply not be acknowledged yet.
    pub ack_grace_secs: i64,
}

/// `RECONCILE_STALE_SECS`, default three intervals plus two minutes: a pass
/// can run long (paced broker calls), and one slow pass is not a stall.
pub fn stale_after_secs(reconcile: Option<&(Arc<ReconcileBeat>, Duration)>) -> i64 {
    let interval = reconcile.map(|(_, i)| i.as_secs() as i64).unwrap_or(60);
    common::config::env_parse("RECONCILE_STALE_SECS", 3 * interval + 120)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReconcileKind {
    Disabled,
    Starting,
    Running,
    FetchFailing,
    /// The fetch worked, but what it recovered could not all be recorded:
    /// a synthetic update failed to produce, or the stale-pending query
    /// failed.
    RecoveryFailing,
    ProtectionFailing,
    Stalled,
}

/// First match wins: a stalled loop's last outcome is history, and a
/// protection failure outranks a fetch failure (a position is exposed). A
/// protection sweep that could not read its candidates examined nothing,
/// so it is a protection failure, never "running".
pub fn classify_reconcile(
    started_ns: Option<i64>,
    last: Option<PassRecord>,
    now_ns: i64,
    stale_after_secs: i64,
) -> ReconcileKind {
    let Some(started) = started_ns else {
        return ReconcileKind::Disabled;
    };
    let stale_ns = stale_after_secs.saturating_mul(1_000_000_000);
    let Some(p) = last else {
        return if now_ns - started > stale_ns {
            ReconcileKind::Stalled
        } else {
            ReconcileKind::Starting
        };
    };
    if now_ns - p.at_ns > stale_ns {
        ReconcileKind::Stalled
    } else if p.protect_failed > 0 || p.uncovered_instruments > 0 || p.protect_read_failed {
        ReconcileKind::ProtectionFailing
    } else if !p.fetch_ok {
        ReconcileKind::FetchFailing
    } else if p.produce_errors > 0
        || p.pending_read_failed
        || p.pending_write_errors > 0
        || p.pending_unconfirmed > 0
    {
        ReconcileKind::RecoveryFailing
    } else {
        ReconcileKind::Running
    }
}

/// Whether the last pass fetched the broker's orders on a loop that is not
/// stalled: only then would a missed update have been recovered by now.
/// From the pass itself, never from the priority-collapsed kind, which
/// reads `protection_failing` even when the fetch failed too.
pub fn reconcile_fetching(kind: ReconcileKind, last: Option<PassRecord>) -> bool {
    !matches!(
        kind,
        ReconcileKind::Disabled | ReconcileKind::Starting | ReconcileKind::Stalled
    ) && last.is_some_and(|p| p.fetch_ok)
}

/// What the ledger holds about broker updates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UpdateFacts {
    pub last_stream_event_age_secs: Option<i64>,
    pub last_reconcile_event_age_secs: Option<i64>,
    /// The newest `submitted` order; `None` when there is none.
    pub last_submitted_age_secs: Option<i64>,
    pub last_submitted_stream_seen: bool,
    pub last_submitted_reconcile_seen: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BrokerUpdatesKind {
    NoOrders,
    Confirmed,
    AwaitingAck,
    ReconcileOnly,
    /// Reconcile fetches, yet neither its synthetic nor the stream reached
    /// the ledger: the OMS consume path (or reconcile's produce) is the fault.
    NotRecording,
    /// The stream did not report it, and reconcile is off, stalled or
    /// failing its fetch: nothing will.
    Unconfirmed,
}

pub fn classify_broker_updates(
    f: &UpdateFacts,
    reconcile_fetching: bool,
    interval_secs: i64,
    ack_grace_secs: i64,
) -> BrokerUpdatesKind {
    let Some(age) = f.last_submitted_age_secs else {
        return BrokerUpdatesKind::NoOrders;
    };
    if f.last_submitted_stream_seen {
        return BrokerUpdatesKind::Confirmed;
    }
    if age < ack_grace_secs {
        return BrokerUpdatesKind::AwaitingAck;
    }
    if f.last_submitted_reconcile_seen {
        return BrokerUpdatesKind::ReconcileOnly;
    }
    if reconcile_fetching && age > ack_grace_secs + interval_secs {
        return BrokerUpdatesKind::NotRecording;
    }
    BrokerUpdatesKind::Unconfirmed
}

/// One statement. The two `max(processed_at)` reads walk
/// `oms_order_events_processed_at_idx` (0023) newest first; the newest
/// submitted order is found through `order_submissions_submitted_ts_idx`.
pub async fn broker_update_facts(pool: &PgPool) -> Result<UpdateFacts, sqlx::Error> {
    let r = sqlx::query(
        "SELECT
           (SELECT EXTRACT(EPOCH FROM now() - max(processed_at))::bigint
              FROM oms_order_events WHERE idempotency_key LIKE 'stream:%') AS stream_age,
           (SELECT EXTRACT(EPOCH FROM now() - max(processed_at))::bigint
              FROM oms_order_events WHERE idempotency_key LIKE 'recon:%') AS recon_age,
           s.submitted_age, s.stream_seen, s.recon_seen
         FROM (SELECT 1) one
         LEFT JOIN LATERAL (
           SELECT extract(epoch from now())::bigint - o.ts_submitted / 1000000000 AS submitted_age,
                  EXISTS (SELECT 1 FROM oms_order_events e
                           WHERE e.order_id = o.client_order_id
                             AND e.idempotency_key LIKE 'stream:%') AS stream_seen,
                  EXISTS (SELECT 1 FROM oms_order_events e
                           WHERE e.order_id = o.client_order_id
                             AND e.idempotency_key LIKE 'recon:%') AS recon_seen
           FROM order_submissions o
           WHERE o.status = 'submitted'
           ORDER BY o.ts_submitted DESC
           LIMIT 1) s ON true",
    )
    .fetch_one(pool)
    .await?;
    Ok(UpdateFacts {
        last_stream_event_age_secs: r.get("stream_age"),
        last_reconcile_event_age_secs: r.get("recon_age"),
        last_submitted_age_secs: r.get("submitted_age"),
        last_submitted_stream_seen: r.get::<Option<bool>, _>("stream_seen").unwrap_or(false),
        last_submitted_reconcile_seen: r.get::<Option<bool>, _>("recon_seen").unwrap_or(false),
    })
}

pub fn router(st: OrderPathState) -> Router {
    Router::new()
        .route("/system/order-path", get(order_path))
        .with_state(st)
}

async fn order_path(State(st): State<OrderPathState>) -> axum::response::Response {
    let facts = match broker_update_facts(&st.pool).await {
        Ok(f) => f,
        Err(e) => {
            tracing::error!(error = %e, "order-path facts query failed");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "order-path status unavailable" })),
            )
                .into_response();
        }
    };
    let now = common::time::now_unix_ns();
    let beat = st.reconcile.as_ref().map(|(b, _)| b);
    let interval_secs = st.reconcile.as_ref().map(|(_, i)| i.as_secs() as i64);
    let last = beat.and_then(|b| b.snapshot());
    let kind = classify_reconcile(beat.map(|b| b.started_ns), last, now, st.stale_after_secs);
    let updates = classify_broker_updates(
        &facts,
        reconcile_fetching(kind, last),
        interval_secs.unwrap_or(0),
        st.ack_grace_secs,
    );
    Json(serde_json::json!({
        "reconcile": {
            "enabled": beat.is_some(),
            "scope": "instance",
            "interval_secs": interval_secs,
            "stale_after_secs": st.stale_after_secs,
            "last_pass_age_secs": last.map(|p| (now - p.at_ns).max(0) / 1_000_000_000),
            "last_fetch_ok": last.map(|p| p.fetch_ok),
            "last_protect_failed": last.map(|p| p.protect_failed),
            "last_uncovered_instruments": last.map(|p| p.uncovered_instruments),
            "last_protect_read_failed": last.map(|p| p.protect_read_failed),
            "last_produce_errors": last.map(|p| p.produce_errors),
            "last_pending_read_failed": last.map(|p| p.pending_read_failed),
            "last_pending_write_errors": last.map(|p| p.pending_write_errors),
            "last_page_truncated": last.map(|p| p.page_truncated),
            "last_pending_unconfirmed": last.map(|p| p.pending_unconfirmed),
            "kind": kind,
        },
        "broker_updates": {
            "ack_grace_secs": st.ack_grace_secs,
            "last_stream_event_age_secs": facts.last_stream_event_age_secs,
            "last_reconcile_event_age_secs": facts.last_reconcile_event_age_secs,
            "last_submitted_age_secs": facts.last_submitted_age_secs,
            "last_submitted_stream_seen": facts.last_submitted_age_secs.map(|_| facts.last_submitted_stream_seen),
            "last_submitted_reconcile_seen": facts.last_submitted_age_secs.map(|_| facts.last_submitted_reconcile_seen),
            "kind": updates,
        },
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: i64 = 1_000_000_000;

    fn pass(at_s: i64, fetch_ok: bool, failed: u64, uncovered: u64) -> Option<PassRecord> {
        Some(PassRecord {
            at_ns: at_s * S,
            fetch_ok,
            protect_failed: failed,
            uncovered_instruments: uncovered,
            protect_read_failed: false,
            produce_errors: 0,
            pending_read_failed: false,
            pending_write_errors: 0,
            page_truncated: false,
            pending_unconfirmed: 0,
        })
    }

    #[test]
    fn reconcile_kinds_in_priority_order() {
        let now = 10_000 * S;
        assert_eq!(
            classify_reconcile(None, None, now, 300),
            ReconcileKind::Disabled
        );
        assert_eq!(
            classify_reconcile(Some(now - 10 * S), None, now, 300),
            ReconcileKind::Starting
        );
        assert_eq!(
            classify_reconcile(Some(now - 400 * S), None, now, 300),
            ReconcileKind::Stalled
        );
        assert_eq!(
            classify_reconcile(Some(0), pass(9_990, true, 0, 0), now, 300),
            ReconcileKind::Running
        );
        assert_eq!(
            classify_reconcile(Some(0), pass(9_990, false, 0, 0), now, 300),
            ReconcileKind::FetchFailing
        );
        // Protection outranks a failed fetch: a position is exposed.
        assert_eq!(
            classify_reconcile(Some(0), pass(9_990, false, 1, 0), now, 300),
            ReconcileKind::ProtectionFailing
        );
        assert_eq!(
            classify_reconcile(Some(0), pass(9_990, true, 0, 2), now, 300),
            ReconcileKind::ProtectionFailing
        );
        // A stalled loop's last outcome is history.
        assert_eq!(
            classify_reconcile(Some(0), pass(9_000, true, 3, 0), now, 300),
            ReconcileKind::Stalled
        );
    }

    #[test]
    fn a_pass_whose_parts_failed_is_never_running() {
        let now = 10_000 * S;
        let with = |f: &dyn Fn(&mut PassRecord)| {
            let mut p = pass(9_990, true, 0, 0).unwrap();
            f(&mut p);
            classify_reconcile(Some(0), Some(p), now, 300)
        };
        // The sweep's own read failed: no position was examined.
        assert_eq!(
            with(&|p| p.protect_read_failed = true),
            ReconcileKind::ProtectionFailing
        );
        assert_eq!(
            with(&|p| p.produce_errors = 2),
            ReconcileKind::RecoveryFailing
        );
        assert_eq!(
            with(&|p| p.pending_read_failed = true),
            ReconcileKind::RecoveryFailing
        );
        assert_eq!(
            with(&|p| p.pending_write_errors = 1),
            ReconcileKind::RecoveryFailing
        );
        // A row the full page could not resolve and the per-key read did not
        // either is unrecovered, not merely noted.
        assert_eq!(
            with(&|p| p.pending_unconfirmed = 1),
            ReconcileKind::RecoveryFailing
        );
        // A full page on its own is not a failure: every row it held was
        // resolved and every row it did not hold was confirmed by key.
        assert_eq!(with(&|p| p.page_truncated = true), ReconcileKind::Running);
        // A failed fetch outranks a recovery failure: nothing was fetched.
        assert_eq!(
            with(&|p| {
                p.fetch_ok = false;
                p.produce_errors = 1;
            }),
            ReconcileKind::FetchFailing
        );
    }

    fn facts(age: Option<i64>, stream: bool, recon: bool) -> UpdateFacts {
        UpdateFacts {
            last_submitted_age_secs: age,
            last_submitted_stream_seen: stream,
            last_submitted_reconcile_seen: recon,
            ..Default::default()
        }
    }

    #[test]
    fn broker_update_kinds() {
        use BrokerUpdatesKind::*;
        let k = |f, fetching| classify_broker_updates(&f, fetching, 60, 120);
        assert_eq!(k(facts(None, false, false), true), NoOrders);
        assert_eq!(k(facts(Some(9_999), true, false), false), Confirmed);
        assert_eq!(k(facts(Some(30), false, false), false), AwaitingAck);
        assert_eq!(k(facts(Some(600), false, true), true), ReconcileOnly);
        // Reconcile fetches and still nothing arrived: the consume path.
        assert_eq!(k(facts(Some(600), false, false), true), NotRecording);
        // Inside one interval after the grace: reconcile may not have passed yet.
        assert_eq!(k(facts(Some(150), false, false), true), Unconfirmed);
        // Reconcile is not fetching: nothing could have recovered it.
        assert_eq!(k(facts(Some(600), false, false), false), Unconfirmed);
    }

    #[test]
    fn fetching_comes_from_the_pass_not_the_collapsed_kind() {
        use ReconcileKind::*;
        let ok = pass(9_990, true, 0, 0);
        assert!(reconcile_fetching(Running, ok));
        assert!(reconcile_fetching(RecoveryFailing, ok));
        assert!(reconcile_fetching(
            ProtectionFailing,
            pass(9_990, true, 1, 0)
        ));
        // Protection outranks the failed fetch in the kind; the fetch still
        // failed, so a missing update is unconfirmed, not "not recording".
        let failed_fetch = pass(9_990, false, 1, 0);
        assert!(!reconcile_fetching(ProtectionFailing, failed_fetch));
        assert_eq!(
            classify_broker_updates(
                &facts(Some(600), false, false),
                reconcile_fetching(ProtectionFailing, failed_fetch),
                60,
                120
            ),
            BrokerUpdatesKind::Unconfirmed
        );
        for k in [Disabled, Starting, Stalled] {
            assert!(!reconcile_fetching(k, ok), "{k:?}");
        }
        assert!(!reconcile_fetching(Running, None));
    }

    #[test]
    fn kinds_serialize_snake_case() {
        assert_eq!(
            serde_json::to_value(ReconcileKind::FetchFailing).unwrap(),
            "fetch_failing"
        );
        assert_eq!(
            serde_json::to_value(BrokerUpdatesKind::NotRecording).unwrap(),
            "not_recording"
        );
        assert_eq!(
            serde_json::to_value(ReconcileKind::RecoveryFailing).unwrap(),
            "recovery_failing"
        );
    }
}
