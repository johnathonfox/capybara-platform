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
    ProtectionFailing,
    Stalled,
}

/// First match wins: a stalled loop's last outcome is history, and a
/// protection failure outranks a fetch failure (a position is exposed).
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
    } else if p.protect_failed > 0 || p.uncovered_instruments > 0 {
        ReconcileKind::ProtectionFailing
    } else if !p.fetch_ok {
        ReconcileKind::FetchFailing
    } else {
        ReconcileKind::Running
    }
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
    /// Reconcile runs, yet neither its synthetic nor the stream reached the
    /// ledger: the OMS consume path (or reconcile's produce) is the fault.
    NotRecording,
    /// The stream did not report it, and reconcile is off, stalled or
    /// failing its fetch: nothing will.
    Unconfirmed,
}

pub fn classify_broker_updates(
    f: &UpdateFacts,
    reconcile: ReconcileKind,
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
    let reconcile_working = matches!(
        reconcile,
        ReconcileKind::Running | ReconcileKind::ProtectionFailing
    );
    if reconcile_working && age > ack_grace_secs + interval_secs {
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
    let updates =
        classify_broker_updates(&facts, kind, interval_secs.unwrap_or(0), st.ack_grace_secs);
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
        use ReconcileKind::*;
        let k = |f, r| classify_broker_updates(&f, r, 60, 120);
        assert_eq!(k(facts(None, false, false), Running), NoOrders);
        assert_eq!(k(facts(Some(9_999), true, false), Disabled), Confirmed);
        assert_eq!(k(facts(Some(30), false, false), Disabled), AwaitingAck);
        assert_eq!(k(facts(Some(600), false, true), Running), ReconcileOnly);
        // Reconcile runs and still nothing arrived: the consume path.
        assert_eq!(k(facts(Some(600), false, false), Running), NotRecording);
        assert_eq!(
            k(facts(Some(600), false, false), ProtectionFailing),
            NotRecording
        );
        // Inside one interval after the grace: reconcile may not have passed yet.
        assert_eq!(k(facts(Some(150), false, false), Running), Unconfirmed);
        for r in [Disabled, Stalled, FetchFailing, Starting] {
            assert_eq!(k(facts(Some(600), false, false), r), Unconfirmed, "{r:?}");
        }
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
    }
}
