//! Strategy liveness: the beat bot-runtime sends, and the drift query that
//! turns silence into an alarm (R-BL6).
//!
//! The defect this closes is not "the Deployment YAML is manual" — it is that a
//! strategy can be `approved` + `active` in the registry with **nothing
//! running, and nothing anywhere noticing**.
//!
//! core-api has no Kubernetes API access by design, so it can only know what
//! bot-runtime tells it. That constraint sets the shape:
//!
//! - The beat is **periodic**, not one-shot, because a pod that *died* has to
//!   look different from one that is merely quiet.
//! - The beat is sent **while idle too**. Idle pods stay up, so without an idle
//!   beat "no row" would mean both "never deployed" and "deployed and correctly
//!   dormant".
//! - Staleness is measured against the **server's** receipt time, never the
//!   bot's `ts_ns`. A pod with a frozen clock would otherwise report itself
//!   perpetually fresh, which is precisely the dead-pod-looking-alive case.
//!
//! It deliberately does not reuse `handover::record_running_version`: that call
//! carries position marks and fires once per version change, and making it
//! periodic would re-stamp marks on every beat and corrupt the P&L attribution
//! it exists to protect.

use sqlx::{PgPool, Row};

/// Record one beat. Upsert: liveness is a "how old is the newest" question, so
/// a growing log would cost storage for no extra signal.
///
/// `running_version = None` is IDLE and healthy — the pod is alive and
/// correctly running nothing because no version is active.
pub async fn record_beat(
    pool: &PgPool,
    strategy_id: &str,
    running_version: Option<i32>,
    ts_ns: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO strategy_heartbeats (strategy_id, running_version, ts_ns, received_at)
         VALUES ($1, $2, $3, now())
         ON CONFLICT (strategy_id) DO UPDATE
           SET running_version = EXCLUDED.running_version,
               ts_ns           = EXCLUDED.ts_ns,
               received_at     = now()",
    )
    .bind(strategy_id)
    .bind(running_version)
    .bind(ts_ns)
    .execute(pool)
    .await?;
    Ok(())
}

/// Why a strategy that should be running is not confirmed running.
///
/// Two distinct causes, kept apart on purpose: they mean different things to an
/// operator and they are fixed differently. Collapsing them into one "unhealthy"
/// flag is the kind of narrowing that made the panic screen cry wolf (B5-BL9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriftKind {
    /// A version is active and **no beat has ever arrived**. Nothing was ever
    /// deployed for this strategy — the controller never made a Deployment, or
    /// it never reached a running pod.
    NeverDeployed,
    /// Beats arrived and then **stopped**. The pod died, lost its network, or
    /// wedged. This is the case a never-deployed-only check would miss.
    Stale,
    /// A beat is current, but the pod says it is running a **different version**
    /// than the pointer selects. A restart is mid-flight, or the pod failed to
    /// pick up an activation.
    WrongVersion,
}

impl DriftKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            DriftKind::NeverDeployed => "never_deployed",
            DriftKind::Stale => "stale",
            DriftKind::WrongVersion => "wrong_version",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drift {
    pub strategy_id: String,
    /// The version the registry says should be running.
    pub active_version: i32,
    /// What the last beat said, when there was one.
    pub reported_version: Option<i32>,
    /// Age of the last beat in seconds; `None` when no beat ever arrived.
    pub last_beat_age_secs: Option<i64>,
    pub kind: DriftKind,
}

/// Classify one strategy from its pointer and its last beat.
///
/// Pure, so every branch is testable without a database or a clock. That
/// matters more than usual here: this decides whether an alarm fires, and an
/// alarm nobody trusts is worse than none — it trains you to ignore it.
pub fn classify(
    active_version: i32,
    reported_version: Option<i32>,
    last_beat_age_secs: Option<i64>,
    stale_after_secs: i64,
) -> Option<DriftKind> {
    let Some(age) = last_beat_age_secs else {
        return Some(DriftKind::NeverDeployed);
    };
    if age > stale_after_secs {
        return Some(DriftKind::Stale);
    }
    // A fresh beat reporting no version means the pod believes it is idle while
    // the registry says a version is active. That is a real disagreement, not
    // the healthy idle case -- healthy idle is "no active version at all", and
    // such strategies are never enumerated here.
    if reported_version != Some(active_version) {
        return Some(DriftKind::WrongVersion);
    }
    None
}

/// Every strategy whose pointer says a version should be running, but whose
/// beats do not confirm it.
///
/// Enumerates from `strategy_active_versions`, so a strategy with no active
/// version is correctly absent: nothing is supposed to be running, so silence
/// is the right answer and not a drift.
pub async fn drifted(pool: &PgPool, stale_after_secs: i64) -> Result<Vec<Drift>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT a.id AS strategy_id,
                a.version AS active_version,
                h.running_version AS reported_version,
                CASE WHEN h.received_at IS NULL THEN NULL
                     ELSE EXTRACT(EPOCH FROM (now() - h.received_at))::bigint
                END AS age_secs
         FROM strategy_active_versions a
         LEFT JOIN strategy_heartbeats h ON h.strategy_id = a.id
         ORDER BY a.id",
    )
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .filter_map(|r| {
            let active_version: i32 = r.get("active_version");
            let reported_version: Option<i32> = r.get("reported_version");
            let age: Option<i64> = r.get("age_secs");
            classify(active_version, reported_version, age, stale_after_secs).map(|kind| Drift {
                strategy_id: r.get("strategy_id"),
                active_version,
                reported_version,
                last_beat_age_secs: age,
                kind,
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const STALE: i64 = 180;

    #[test]
    fn a_matching_fresh_beat_is_not_drift() {
        assert_eq!(classify(3, Some(3), Some(10), STALE), None);
    }

    /// The case a never-deployed-only check would miss, and the reason the beat
    /// is periodic rather than one-shot.
    #[test]
    fn beats_that_stopped_are_stale_not_never_deployed() {
        assert_eq!(
            classify(3, Some(3), Some(STALE + 1), STALE),
            Some(DriftKind::Stale)
        );
    }

    #[test]
    fn no_beat_at_all_is_never_deployed() {
        assert_eq!(
            classify(3, None, None, STALE),
            Some(DriftKind::NeverDeployed)
        );
    }

    /// Exactly at the threshold is still healthy — the alarm trips on strictly
    /// older. A boundary that fires AT the threshold turns a beat arriving one
    /// scheduler tick late into an alarm, and false alarms are how a drift
    /// alarm stops being trusted.
    #[test]
    fn the_staleness_boundary_is_exclusive() {
        assert_eq!(classify(3, Some(3), Some(STALE), STALE), None);
        assert_eq!(
            classify(3, Some(3), Some(STALE + 1), STALE),
            Some(DriftKind::Stale)
        );
    }

    #[test]
    fn a_fresh_beat_on_the_wrong_version_is_drift() {
        assert_eq!(
            classify(4, Some(3), Some(10), STALE),
            Some(DriftKind::WrongVersion)
        );
    }

    /// A pod reporting idle while the registry has a version active is a real
    /// disagreement. Healthy idle never reaches here — those strategies have no
    /// active version, so `drifted` does not enumerate them at all.
    #[test]
    fn a_fresh_idle_beat_against_an_active_pointer_is_drift() {
        assert_eq!(
            classify(3, None, Some(10), STALE),
            Some(DriftKind::WrongVersion)
        );
    }

    /// Staleness wins over a version mismatch: if the beat is old, what it said
    /// is not evidence of anything. Reporting `WrongVersion` for a dead pod
    /// would send an operator to redeploy a version when the pod is gone.
    #[test]
    fn staleness_is_decided_before_the_version_comparison() {
        assert_eq!(
            classify(4, Some(3), Some(STALE + 1), STALE),
            Some(DriftKind::Stale)
        );
    }
}
