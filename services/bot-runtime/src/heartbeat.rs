//! Periodic liveness beat (R-BL6).
//!
//! A strategy can be `approved` + `active` in the registry with nothing running
//! and nothing noticing. core-api has no Kubernetes API access by design, so
//! the only way it can tell a live pod from a dead one is if the pod says so.
//!
//! Two properties do the work, and both are easy to lose in a "simplification":
//!
//! 1. **It beats while IDLE.** An idle pod stays up (R-BL6 decision), so an
//!    idle pod that stayed silent would be indistinguishable from one that was
//!    never deployed. `running_version: None` is the idle signal, and it is a
//!    healthy state.
//! 2. **A failed beat never ends the process.** Losing core-api briefly must
//!    not take down a bot that is trading correctly. A missed beat degrades
//!    into a drift alarm, which is the safe direction: core-api says "not
//!    confirmed running" rather than the pod killing itself over a monitoring
//!    call.

use crate::registry_client::RegistryClient;

/// Beat forever. Intended to be `tokio::spawn`ed; never returns.
pub async fn beat_forever<R: RegistryClient>(
    client: &R,
    id: &str,
    running_version: Option<i32>,
    interval_secs: u64,
) {
    let period = std::time::Duration::from_secs(interval_secs.max(1));
    loop {
        beat_once(client, id, running_version).await;
        tokio::time::sleep(period).await;
    }
}

/// One beat. Split out so the failure behaviour is testable without running a
/// loop — the property that matters is that an error is swallowed, and a test
/// that had to race a loop to prove it would be flaky.
pub async fn beat_once<R: RegistryClient>(client: &R, id: &str, running_version: Option<i32>) {
    let ts_ns = common::time::now_unix_ns();
    if let Err(e) = client.heartbeat(id, running_version, ts_ns).await {
        // Warn, never propagate. See the module doc: a monitoring call must not
        // be able to stop a bot that is trading correctly.
        tracing::warn!(error = %e, id, "heartbeat failed; will retry next interval");
        metrics::counter!("heartbeat_failures_total").increment(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core_api_client::CoreApiError;
    use std::sync::{Arc, Mutex};

    /// (strategy id, reported version) per beat.
    type Beat = (String, Option<i32>);

    #[derive(Default)]
    struct Recorder {
        beats: Arc<Mutex<Vec<Beat>>>,
        fail: bool,
    }

    impl RegistryClient for Recorder {
        async fn active_version(&self, _id: &str) -> Result<Option<i32>, CoreApiError> {
            Ok(None)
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
            id: &str,
            running_version: Option<i32>,
            _ts_ns: i64,
        ) -> Result<(), CoreApiError> {
            self.beats
                .lock()
                .unwrap()
                .push((id.to_string(), running_version));
            if self.fail {
                return Err(CoreApiError::Status(500, "boom".into()));
            }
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

    #[tokio::test]
    async fn a_running_bot_reports_its_version() {
        let r = Recorder::default();
        beat_once(&r, "btc-reversion-v1", Some(3)).await;
        assert_eq!(
            *r.beats.lock().unwrap(),
            vec![("btc-reversion-v1".to_string(), Some(3))]
        );
    }

    /// The case the whole feature turns on. An idle pod that stayed silent
    /// would be indistinguishable from one that was never deployed, and
    /// "never deployed" is the alarm this exists to raise.
    #[tokio::test]
    async fn an_idle_bot_still_beats_reporting_no_version() {
        let r = Recorder::default();
        beat_once(&r, "btc-reversion-v1", None).await;
        assert_eq!(
            *r.beats.lock().unwrap(),
            vec![("btc-reversion-v1".to_string(), None)],
            "an idle pod must beat, carrying None rather than staying quiet"
        );
    }

    /// A monitoring call must never be able to stop a bot that is trading
    /// correctly. `beat_once` returns `()` precisely so there is no error for a
    /// caller to propagate by accident.
    #[tokio::test]
    async fn a_failed_beat_is_swallowed() {
        let r = Recorder {
            fail: true,
            ..Default::default()
        };
        beat_once(&r, "btc-reversion-v1", Some(3)).await; // must not panic
        assert_eq!(r.beats.lock().unwrap().len(), 1, "it still attempted");
    }
}
