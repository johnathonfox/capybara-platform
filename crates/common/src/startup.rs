//! Retrying a startup dependency connect, and staying loud when it never
//! succeeds.
//!
//! Every deployable decides at boot which routers to mount, and that decision
//! is made once: core-api mounts `/auth/*` and the order path only if it has a
//! Postgres pool, the gateway mounts `/ws` only if it has a Redis connection.
//! A single failed connect therefore shapes the process for its whole life.
//!
//! **O-3.** On 2026-08-12 a docker restart brought core-api and the gateway up
//! before CoreDNS was serving, both got
//! `failed to lookup address information: Temporary failure in name
//! resolution`, and both fell back to health-only permanently. Neither
//! retried. Both pods then reported `1/1 Running` indefinitely, because
//! health-only is exactly what a health probe measures — so nothing escalated
//! and nothing recovered until a human ran `kubectl rollout restart`. The two
//! surfaced as unrelated user-visible bugs: login answered "Invalid username,
//! password, or code" (there was no `/auth/*` at all, and a 404 is
//! indistinguishable from a rejection) and the Dashboard sat on
//! "reconnecting…" — the same symptom as a Traefik routing bug fixed the day
//! before, from an entirely unrelated cause.
//!
//! The race it lost is measured in seconds; the outage it was treated as is
//! unbounded. [`connect_with_retry`] closes that gap without changing what a
//! genuine outage does: it retries on the backoff below, and if the dependency
//! is still unreachable when the budget runs out it returns `None` and the
//! caller degrades exactly as it always did. Services here are deliberately
//! allowed to boot degraded rather than crash (the gateway is read-only
//! fan-out; core-api must still answer `/healthz`), so this does not make a
//! missing dependency fatal.
//!
//! What it does change is that degradation stops being silent — see
//! [`warn_degraded_forever`]. "Says so exactly once, at boot, in a log nobody
//! is tailing" was half of why O-3 went unnoticed.
//!
//! **This is for dependencies that may arrive late, not for absent config.**
//! feed-handlers without Alpaca credentials, mcp-server without its tokens and
//! bot-runtime without a spec path also boot health-only, and those must NOT
//! use this: a credential that was never supplied does not become supplied by
//! waiting, so retrying would only delay a correct answer.

use std::time::Duration;

/// Starting delay for [`delay_for`].
const BACKOFF_BASE: Duration = Duration::from_secs(1);

/// Upper bound on a single [`delay_for`] wait.
const BACKOFF_MAX: Duration = Duration::from_secs(30);

/// How long [`connect_with_retry`] keeps trying before giving up and letting
/// the caller degrade.
///
/// Two minutes is chosen against the failure it exists for: a node reboot,
/// where CoreDNS and the dependency pods land within seconds of each other and
/// a couple of retries is plenty. It is deliberately not "forever" — that would
/// hold the process short of serving `/healthz`, and a failing liveness probe
/// turns a recoverable degraded boot into a CrashLoopBackOff, which recovers
/// more slowly than the degraded process would have.
const BUDGET: Duration = Duration::from_secs(120);

/// Interval between reminders that a service is running degraded.
const NAG_INTERVAL: Duration = Duration::from_secs(300);

/// Delay before retry `attempt` (0-indexed). Exponential from [`BACKOFF_BASE`],
/// capped at [`BACKOFF_MAX`].
///
/// Deterministic — no jitter — so it is unit-testable. The shift is clamped
/// before computing `BACKOFF_BASE * 2^shift` so a large `attempt` cannot
/// overflow `Duration`.
pub fn delay_for(attempt: u32) -> Duration {
    let shift = attempt.min(5); // 1s * 2^5 = 32s already exceeds the 30s cap.
    let scaled = BACKOFF_BASE * (1u32 << shift);
    scaled.min(BACKOFF_MAX)
}

/// Run `connect` until it succeeds or [`BUDGET`] is spent, backing off between
/// attempts. `Some` on success; `None` when the budget ran out, which the
/// caller should treat exactly as it treated a single failed connect before.
///
/// `dependency` names the thing being connected to (`"postgres"`, `"redis"`)
/// and appears in every log line. Errors are logged with the attempt number and
/// nothing else about them is inspected, so a caller must not bake a
/// credential into the error it returns — the two current callers pass through
/// sqlx/redis errors, which carry the host but not the password.
///
/// The first attempt runs immediately, so a healthy dependency costs nothing.
pub async fn connect_with_retry<T, E, F, Fut>(dependency: &str, mut connect: F) -> Option<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, E>>,
    E: std::fmt::Display,
{
    let started = tokio::time::Instant::now();
    let mut attempt: u32 = 0;
    loop {
        match connect().await {
            Ok(value) => {
                if attempt > 0 {
                    tracing::info!(
                        dependency,
                        attempt,
                        elapsed_secs = started.elapsed().as_secs(),
                        "dependency reachable after retrying"
                    );
                }
                return Some(value);
            }
            Err(e) => {
                let elapsed = started.elapsed();
                let delay = delay_for(attempt);
                // Compare against the budget INCLUDING the sleep about to be
                // taken: waking only to find the budget already spent would
                // burn the whole delay for nothing.
                if elapsed + delay >= BUDGET {
                    tracing::error!(
                        dependency,
                        error = %e,
                        attempt,
                        elapsed_secs = elapsed.as_secs(),
                        "dependency still unreachable after retrying; continuing degraded"
                    );
                    return None;
                }
                tracing::warn!(
                    dependency,
                    error = %e,
                    attempt,
                    retry_in_secs = delay.as_secs(),
                    "dependency unreachable; retrying"
                );
                tokio::time::sleep(delay).await;
                attempt = attempt.saturating_add(1);
            }
        }
    }
}

/// Spawn a task that repeats `what` at [`NAG_INTERVAL`] for the life of the
/// process, and set a gauge so the state is alertable.
///
/// Call this after degrading. A service that announces its own crippling once,
/// at boot, and thereafter looks identical to a healthy one is the other half
/// of O-3: `1/1 Running` for hours while `/auth/*` did not exist. Routers are
/// chosen at boot and cannot be mounted later, so this repairs nothing — it
/// makes the state impossible to mistake for healthy while waiting for the
/// restart that will.
pub fn warn_degraded_forever(service: &'static str, what: &'static str) {
    metrics::gauge!("service_degraded", "service" => service).set(1.0);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(NAG_INTERVAL).await;
            tracing::warn!(
                service,
                degraded = what,
                "still running degraded; a restart is required to recover \
                 (routers are chosen at boot and cannot be mounted later)"
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    #[test]
    fn delay_grows_then_caps() {
        assert_eq!(delay_for(0), Duration::from_secs(1));
        assert_eq!(delay_for(1), Duration::from_secs(2));
        assert_eq!(delay_for(2), Duration::from_secs(4));
        assert_eq!(
            delay_for(5),
            Duration::from_secs(30),
            "32s clamps to the cap"
        );
    }

    /// The loop runs to a budget, not a fixed count, so a large `attempt` must
    /// not overflow `Duration` on the shift.
    #[test]
    fn a_large_attempt_does_not_overflow() {
        assert_eq!(delay_for(u32::MAX), BACKOFF_MAX);
    }

    #[tokio::test]
    async fn a_healthy_dependency_costs_no_delay() {
        let started = tokio::time::Instant::now();
        let got: Option<u8> =
            connect_with_retry("postgres", || async { Ok::<u8, String>(7) }).await;
        assert_eq!(got, Some(7));
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "first attempt must run immediately"
        );
    }

    /// The whole point of O-3: a dependency missing at boot that arrives a
    /// moment later must be picked up without a restart.
    #[tokio::test(start_paused = true)]
    async fn a_dependency_that_arrives_late_is_picked_up() {
        let calls = Arc::new(AtomicU32::new(0));
        let c = calls.clone();
        let got = connect_with_retry("postgres", move || {
            let c = c.clone();
            async move {
                // Fails twice, as an unready CoreDNS would, then resolves.
                if c.fetch_add(1, Ordering::SeqCst) < 2 {
                    Err("Temporary failure in name resolution".to_string())
                } else {
                    Ok(())
                }
            }
        })
        .await;
        assert_eq!(got, Some(()), "recovered without a restart");
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    /// And the contract that keeps a boot-race fix from becoming a crashloop:
    /// a genuinely absent dependency still gives up, so the caller degrades and
    /// the process goes on to serve `/healthz`.
    #[tokio::test(start_paused = true)]
    async fn a_dependency_that_never_arrives_gives_up_and_degrades() {
        let calls = Arc::new(AtomicU32::new(0));
        let c = calls.clone();
        let got: Option<()> = connect_with_retry("redis", move || {
            let c = c.clone();
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                Err::<(), _>("connection refused".to_string())
            }
        })
        .await;
        assert_eq!(got, None);
        assert!(
            calls.load(Ordering::SeqCst) > 1,
            "must have retried, not given up on the first failure"
        );
    }
}
