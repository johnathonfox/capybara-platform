//! Waiting for a startup dependency that may arrive late.
//!
//! **O-3.** On 2026-08-12 a docker restart brought core-api and the gateway up
//! before CoreDNS was serving, both got `failed to lookup address information:
//! Temporary failure in name resolution`, and both fell back to health-only
//! permanently — while reporting `1/1 Running`, because health-only is exactly
//! what a health probe measures. So nothing escalated and nothing recovered
//! until a human ran `kubectl rollout restart`. The two surfaced as unrelated
//! user-visible bugs: login answered "Invalid username, password, or code"
//! (there was no `/auth/*` at all, and a 404 is indistinguishable from a
//! rejection) and the Dashboard sat on "reconnecting…" — the same symptom as a
//! Traefik routing bug fixed the day before, from an entirely unrelated cause.
//! The race it lost was measured in seconds; the outage it was treated as was
//! unbounded.
//!
//! **O-3a.** The first fix retried, but the retry ran before anything served
//! `/healthz`, so it had to fit inside a liveness probe — 15 seconds — and a
//! dependency slower than that still cost the process its routes for good. The
//! budget is gone: callers now run inside
//! [`crate::server::run_service_deferred`], which binds the listener and
//! answers `/healthz` *before* calling any of this, and mounts the real router
//! whenever [`connect_until_ready`] returns. Waiting costs readiness and
//! nothing else, and no wait is too long to survive.
//!
//! **This is for dependencies that may arrive late, not for absent config.**
//! feed-handlers without Alpaca credentials, mcp-server without its tokens and
//! bot-runtime without a spec path boot health-only, and those must NOT use
//! this: a credential that was never supplied does not become supplied by
//! waiting, so retrying would only delay a correct answer. Neither a malformed
//! URL nor a failed migration is repaired by waiting either — those fail boot,
//! so the pod stays unready and says why.

use std::time::Duration;

/// Starting delay for [`delay_for`].
const BACKOFF_BASE: Duration = Duration::from_secs(1);

/// Upper bound on a single [`delay_for`] wait.
const BACKOFF_MAX: Duration = Duration::from_secs(30);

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

/// Run `connect` until it succeeds, backing off between attempts. There is no
/// budget: the caller runs inside [`crate::server::run_service_deferred`], so
/// `/healthz` is being served throughout and waiting costs nothing but
/// readiness.
///
/// `dependency` names the thing being connected to (`"postgres"`, `"redis"`)
/// and appears in every log line and on the gauge. Errors are logged with the
/// attempt number and nothing else about them is inspected, so a caller must
/// not bake a credential into the error it returns — the two current callers
/// pass through sqlx/redis errors, which carry the host but not the password.
///
/// The first attempt runs immediately, so a healthy dependency costs nothing.
pub async fn connect_until_ready<T, E, F, Fut>(dependency: &'static str, mut connect: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, E>>,
    E: std::fmt::Display,
{
    let started = tokio::time::Instant::now();
    let mut attempt: u32 = 0;
    let mut next_nag = crate::deferred::NAG_INTERVAL;
    loop {
        match connect().await {
            Ok(value) => {
                metrics::gauge!("service_waiting_for_dependency", "dependency" => dependency)
                    .set(0.0);
                if attempt > 0 {
                    tracing::info!(
                        dependency,
                        attempt,
                        elapsed_secs = started.elapsed().as_secs(),
                        "dependency reachable after retrying"
                    );
                }
                return value;
            }
            Err(e) => {
                metrics::gauge!("service_waiting_for_dependency", "dependency" => dependency)
                    .set(1.0);
                let elapsed = started.elapsed();
                let delay = delay_for(attempt);
                tracing::warn!(
                    dependency,
                    error = %e,
                    attempt,
                    retry_in_secs = delay.as_secs(),
                    "dependency unreachable; retrying"
                );
                // A wait long enough to matter says so on its own schedule; a
                // line logged once at boot is a line nobody reads.
                if elapsed >= next_nag {
                    tracing::error!(
                        dependency,
                        waiting_secs = elapsed.as_secs(),
                        "still waiting for dependency; routes are not mounted and \
                         this service is not ready"
                    );
                    next_nag += crate::deferred::NAG_INTERVAL;
                }
                tokio::time::sleep(delay).await;
                attempt = attempt.saturating_add(1);
            }
        }
    }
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

    /// The loop runs until the dependency arrives, not for a fixed count, so a
    /// large `attempt` must not overflow `Duration` on the shift.
    #[test]
    fn a_large_attempt_does_not_overflow() {
        assert_eq!(delay_for(u32::MAX), BACKOFF_MAX);
    }

    /// The whole point of O-3: a dependency missing at boot that arrives a
    /// moment later is picked up without a restart. There used to be a
    /// `budget_fits_inside_the_liveness_probe_window` test beside this one,
    /// pinning the retry budget under the kubelet's ~33s kill window. It is
    /// deliberately gone: `run_service_deferred` serves `/healthz` for the whole
    /// wait, so the probe bounds nothing here any more. What replaced it is
    /// `tests/deferred_boot_it.rs`, which proves that property at a socket.
    #[tokio::test(start_paused = true)]
    async fn a_dependency_that_arrives_late_is_picked_up() {
        let calls = Arc::new(AtomicU32::new(0));
        let c = calls.clone();
        let got = connect_until_ready("postgres", move || {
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
        assert_eq!(got, (), "recovered without a restart");
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    /// The O-3a case that the old budgeted retry could not serve: a dependency
    /// that takes minutes. With health served throughout, minutes are fine.
    #[tokio::test(start_paused = true)]
    async fn a_dependency_five_minutes_late_is_still_picked_up() {
        let started = tokio::time::Instant::now();
        let got = connect_until_ready("postgres", move || async move {
            if started.elapsed() < Duration::from_secs(300) {
                Err("Temporary failure in name resolution".to_string())
            } else {
                Ok(7u8)
            }
        })
        .await;
        assert_eq!(got, 7);
        assert!(started.elapsed() >= Duration::from_secs(300));
    }

    /// And there is no deadline it can quit at. The old budget existed only
    /// because nothing served `/healthz` during the wait; something does now.
    #[tokio::test(start_paused = true)]
    async fn there_is_no_budget_to_give_up_at() {
        let calls = Arc::new(AtomicU32::new(0));
        let c = calls.clone();
        let never = connect_until_ready("redis", move || {
            let c = c.clone();
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                Err::<(), _>("connection refused".to_string())
            }
        });
        // Ten virtual minutes in, it is still trying rather than having
        // returned some "gave up" value — the loop has no such value to return.
        assert!(
            tokio::time::timeout(Duration::from_secs(600), never)
                .await
                .is_err(),
            "connect_until_ready must never return without a connection"
        );
        assert!(
            calls.load(Ordering::SeqCst) > 20,
            "expected repeated attempts across ten minutes, got {}",
            calls.load(Ordering::SeqCst)
        );
    }

    #[tokio::test]
    async fn a_healthy_dependency_costs_no_delay_until_ready() {
        let started = tokio::time::Instant::now();
        let got: u8 = connect_until_ready("postgres", || async { Ok::<u8, String>(7) }).await;
        assert_eq!(got, 7);
        assert!(started.elapsed() < Duration::from_millis(100));
    }
}
