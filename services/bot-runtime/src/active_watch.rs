//! Poll the active-version pointer and end the process when it moves.
//! R-BL5, decision 2: **restart, not hot-reload.**
//!
//! Reading the pointer only at boot would mean flipping it administratively did
//! nothing until someone remembered to restart the pod. Instead the process
//! polls and exits cleanly when the pointer differs from the version it booted
//! with; the supervisor restarts it onto the new spec. That is administrative
//! control with restart semantics and no hot-reload machinery — and no
//! cold-start dead zone, because `spec_engine::indicators` holds a rolling
//! window and returns `None` until it fills, so a hot-swapped spec would be
//! blind for `period` bars.
//!
//! A DEACTIVATE (`observed == None`) ends the process too, and any position it
//! holds is deliberately left OPEN, still protected by its broker-held
//! bracket/OCO (principle #6). Deactivate means "stop deciding", not "stop
//! holding" — operator decision, 2026-08-04.

use crate::registry_client::RegistryClient;

/// Whether an observed pointer value ends this process.
///
/// Pure and separately tested: this one predicate is the entire restart policy.
/// Note it is an inequality, not "observed is Some and differs" — an activation
/// while idle (`None` -> `Some`) must also restart, or a pod that booted before
/// anyone activated would idle forever with the pointer set.
pub fn should_exit(booted: Option<i32>, observed: Option<i32>) -> bool {
    booted != observed
}

/// Poll until the pointer differs from `booted`, then return so the caller can
/// exit.
///
/// A failed read is logged, metered and RETRIED — never treated as a
/// deactivation. core-api being briefly unreachable must not take a running bot
/// down, which is the opposite of the boot-time posture, where an unreadable
/// pointer IS fatal (booting idle because core-api blinked would leave the pod
/// trading nothing while the pointer said otherwise).
pub async fn watch<R: RegistryClient>(client: &R, id: &str, booted: Option<i32>, poll_secs: u64) {
    // `max(1)`: a configured 0 would spin the poll loop at full tilt against
    // core-api rather than doing nothing, which is the worse failure.
    let period = std::time::Duration::from_secs(poll_secs.max(1));
    loop {
        tokio::time::sleep(period).await;
        match client.active_version(id).await {
            Ok(observed) => {
                if should_exit(booted, observed) {
                    tracing::info!(
                        strategy_id = id,
                        ?booted,
                        ?observed,
                        "active version changed; exiting so the supervisor restarts onto it"
                    );
                    return;
                }
            }
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    strategy_id = id,
                    "active-pointer poll failed; retrying"
                );
                metrics::counter!("bot_active_poll_errors_total").increment(1);
            }
        }
    }
}

/// Watch until the pointer moves, then stop and DRAIN before returning, so the
/// caller's `std::process::exit` cannot land inside an order unit (#107).
///
/// `exit` runs no destructors and waits for nothing. `HttpOrderSink::submit`
/// holds a `common::shutdown::Critical` across a whole unit -- for a PostFill
/// `Exit`, cancelling the protective stop and then closing -- but only a drain
/// waits for it. SIGTERM went through one; the version flip went straight to
/// `exit`, so a flip between the cancel and the close left the position with
/// its stop cancelled and no close, unprotected until reconcile re-armed it.
pub async fn watch_then_stop<R: RegistryClient>(
    client: &R,
    id: &str,
    booted: Option<i32>,
    poll_secs: u64,
) -> common::shutdown::DrainOutcome {
    watch(client, id, booted, poll_secs).await;
    common::shutdown::stop("bot-runtime").await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core_api_client::CoreApiError;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// The pointer moving is the ONLY thing that ends the process.
    #[test]
    fn only_a_changed_pointer_ends_the_process() {
        assert!(
            !should_exit(Some(3), Some(3)),
            "an unchanged pointer keeps the bot running -- the restart-is-not-a-change case"
        );
        assert!(should_exit(Some(3), Some(4)), "flipped to a new version");
        assert!(should_exit(Some(3), None), "deactivated");
        assert!(
            should_exit(None, Some(1)),
            "activated while idle: an idle pod must pick it up without a manual restart"
        );
        assert!(!should_exit(None, None), "still idle: keep running");
    }

    struct ScriptedClient {
        /// One `active_version` result per call, consumed in order.
        script: Vec<Result<Option<i32>, CoreApiError>>,
        calls: Arc<AtomicUsize>,
    }

    impl RegistryClient for ScriptedClient {
        async fn active_version(&self, _id: &str) -> Result<Option<i32>, CoreApiError> {
            let i = self.calls.fetch_add(1, Ordering::SeqCst);
            match self.script.get(i) {
                Some(Ok(v)) => Ok(*v),
                Some(Err(_)) => Err(CoreApiError::Status(502, "down".into())),
                // Past the end of the script: return something that differs
                // from any `booted` under test, so a run that polls further
                // than expected terminates instead of hanging the suite.
                None => Ok(Some(i32::MAX)),
            }
        }
        async fn spec_at(&self, _id: &str, _v: i32) -> Result<Option<String>, CoreApiError> {
            Ok(None)
        }
        async fn report_running_version(
            &self,
            _id: &str,
            _version: i32,
            _ts_ns: i64,
            _marks: &[(String, rust_decimal::Decimal, rust_decimal::Decimal)],
        ) -> Result<(), CoreApiError> {
            Ok(())
        }

        async fn heartbeat(
            &self,
            _id: &str,
            _running_version: Option<i32>,
            _ts_ns: i64,
        ) -> Result<(), CoreApiError> {
            Ok(())
        }

        async fn risk_state(
            &self,
            _id: &str,
            _version: i32,
        ) -> Result<crate::registry_client::RiskState, CoreApiError> {
            Ok(crate::registry_client::RiskState {
                peak_equity: None,
                halted: false,
            })
        }

        async fn record_peak(
            &self,
            _id: &str,
            _version: i32,
            _peak: rust_decimal::Decimal,
        ) -> Result<(), CoreApiError> {
            Ok(())
        }

        async fn record_halt(
            &self,
            _id: &str,
            _version: i32,
            _ts_ns: i64,
            _reason: &str,
        ) -> Result<(), CoreApiError> {
            Ok(())
        }
    }

    /// A failed poll is retried, not mistaken for a deactivation. Without this,
    /// a momentary core-api blip would exit every running bot at once — the
    /// blast radius being every strategy on the platform simultaneously.
    #[tokio::test(start_paused = true)]
    async fn a_failed_poll_is_retried_rather_than_read_as_a_deactivation() {
        let calls = Arc::new(AtomicUsize::new(0));
        let client = ScriptedClient {
            script: vec![
                Err(CoreApiError::Parse("boom".into())), // transient failure
                Ok(Some(7)),                             // unchanged: keep going
                Ok(None),                                // now genuinely deactivated
            ],
            calls: calls.clone(),
        };

        watch(&client, "r", Some(7), 1).await;

        assert_eq!(
            calls.load(Ordering::SeqCst),
            3,
            "must poll through the error and the unchanged read before exiting"
        );
    }

    /// The happy path: an unchanged pointer keeps polling, a changed one
    /// returns. `start_paused` makes the sleeps instant, so this asserts
    /// ordering without wall-clock time.
    #[tokio::test(start_paused = true)]
    async fn watch_returns_only_once_the_pointer_actually_changes() {
        let calls = Arc::new(AtomicUsize::new(0));
        let client = ScriptedClient {
            script: vec![Ok(Some(2)), Ok(Some(2)), Ok(Some(3))],
            calls: calls.clone(),
        };

        watch(&client, "r", Some(2), 1).await;

        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }
}
