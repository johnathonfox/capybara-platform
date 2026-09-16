//! #107: a version flip must not exit through an in-flight order unit.
//!
//! Its own test binary on purpose: it marks the PROCESS-WIDE drain as stopping
//! and holds a process-wide critical section, which no other test in a shared
//! binary should see.

use std::time::Duration;

use bot_runtime::core_api_client::CoreApiError;
use bot_runtime::registry_client::{RegistryClient, RiskState};
use common::shutdown::DrainOutcome;
use rust_decimal::Decimal;

/// A registry whose pointer has already moved off the booted version.
struct Flipped;

impl RegistryClient for Flipped {
    async fn active_version(&self, _id: &str) -> Result<Option<i32>, CoreApiError> {
        Ok(Some(2))
    }
    async fn spec_at(&self, _id: &str, _v: i32) -> Result<Option<String>, CoreApiError> {
        Ok(None)
    }
    async fn report_running_version(
        &self,
        _id: &str,
        _version: i32,
        _ts_ns: i64,
        _marks: &[(String, Decimal, Decimal)],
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
    async fn risk_state(&self, _id: &str, _version: i32) -> Result<RiskState, CoreApiError> {
        Ok(RiskState {
            peak_equity: None,
            halted: false,
        })
    }
    async fn record_peak(
        &self,
        _id: &str,
        _version: i32,
        _peak: Decimal,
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

/// Real time, not `start_paused`: a paused clock auto-advances through the
/// drain's own deadline the moment the runtime idles, which would report a
/// timeout instead of the wait under test.
#[tokio::test]
async fn a_version_flip_waits_for_the_order_unit_in_flight() {
    // What `HttpOrderSink::submit` holds across cancel-then-close.
    let exit_in_flight = common::shutdown::critical().await;

    let watcher = tokio::spawn(async {
        bot_runtime::active_watch::watch_then_stop(&Flipped, "s", Some(1), 1).await
    });

    // The first poll lands at ~1s and sees the flip.
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    assert!(
        !watcher.is_finished(),
        "the watcher returned -- and main exits -- while an Exit was between \
         cancelling the stop and closing the position"
    );
    assert!(common::shutdown::is_stopping());

    drop(exit_in_flight);
    let outcome = tokio::time::timeout(Duration::from_secs(5), watcher)
        .await
        .expect("returns once the unit finishes")
        .unwrap();
    assert_eq!(outcome, DrainOutcome::Drained);
}
