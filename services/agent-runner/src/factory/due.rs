//! When each scheduled brief may run next.
//!
//! The scheduler used to run a cycle as the process started, so every deploy
//! that rolled agent-runner paid for one and registered another version: the
//! SPY exercise went from version 81 to 83 in three deploys on 2026-12-22.
//! The registry already records when a lineage was last written, so a fresh
//! process reads that and waits out the rest of the interval.

use std::collections::HashMap;
use std::time::Duration;

use crate::factory::brief_schedule::ScheduledBrief;
use crate::promote::client::RegistryClient;

/// The first wait after a failed registry read, doubling up to the second.
const READ_RETRY: Duration = Duration::from_secs(15);
const READ_RETRY_MAX: Duration = Duration::from_secs(600);

pub fn lineage_of(b: &ScheduledBrief) -> String {
    crate::pipeline::lineage::lineage_id(&b.instrument_id, &b.objective, b.strategy_id.as_deref())
}

/// When each lineage last ran: its newest version at boot, then every
/// attempt this process makes, whatever came of it.
#[derive(Debug, Default)]
pub struct LastRuns(HashMap<String, i64>);

impl LastRuns {
    /// Read each brief's newest version from the registry, waiting until it
    /// answers: a deploy restarts core-api alongside this process, and
    /// running because the answer was not there yet is the run this avoids.
    /// Nothing is lost by waiting, since a run cannot register without
    /// core-api either.
    pub async fn read(
        client: &impl RegistryClient,
        schedule: &[ScheduledBrief],
        now_ns: i64,
    ) -> Self {
        let mut out = Self::default();
        for b in schedule {
            let lineage = lineage_of(b);
            let mut wait = READ_RETRY;
            let last = loop {
                match client.last_version_at_ns(&lineage).await {
                    Ok(at) => break at,
                    Err(error) => {
                        tracing::warn!(
                            lineage, %error, retry_secs = wait.as_secs(),
                            "factory: cannot read when this lineage last ran; waiting"
                        );
                        tokio::time::sleep(wait).await;
                        wait = (wait * 2).min(READ_RETRY_MAX);
                    }
                }
            };
            if let Some(at) = last {
                // A clock ahead of ours must not push the next run out past
                // one interval.
                out.0.insert(lineage, at.min(now_ns));
            }
        }
        out
    }

    pub fn ran(&mut self, b: &ScheduledBrief, now_ns: i64) {
        self.0.insert(lineage_of(b), now_ns);
    }

    /// Nanoseconds until `b` may run: zero when it is due or has never run.
    fn wait_ns(&self, b: &ScheduledBrief, interval: Duration, now_ns: i64) -> i64 {
        let interval = i64::try_from(interval.as_nanos()).unwrap_or(i64::MAX);
        self.0.get(&lineage_of(b)).map_or(0, |at| {
            at.saturating_add(interval).saturating_sub(now_ns).max(0)
        })
    }

    pub fn due(
        &self,
        schedule: &[ScheduledBrief],
        interval: Duration,
        now_ns: i64,
    ) -> Vec<ScheduledBrief> {
        schedule
            .iter()
            .filter(|b| self.wait_ns(b, interval, now_ns) == 0)
            .cloned()
            .collect()
    }

    /// How long until the next brief is due; the whole interval for an empty
    /// schedule.
    pub fn next_wait(
        &self,
        schedule: &[ScheduledBrief],
        interval: Duration,
        now_ns: i64,
    ) -> Duration {
        schedule
            .iter()
            .map(|b| self.wait_ns(b, interval, now_ns))
            .min()
            .map_or(interval, |ns| Duration::from_nanos(ns as u64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::promote::client::{FakeRegistryClient, RegistryError};
    use crate::promote::{Registered, RemoteStatus};

    const HOUR: i64 = 3_600_000_000_000;
    const DAY: Duration = Duration::from_secs(86_400);
    const NOW: i64 = 1_000 * HOUR;

    fn brief(id: &str) -> ScheduledBrief {
        ScheduledBrief {
            instrument_id: "SPY.US".into(),
            objective: "o".into(),
            strategy_id: Some(id.into()),
            long_only: true,
        }
    }

    fn registry(answers: Vec<Result<Option<i64>, RegistryError>>) -> FakeRegistryClient {
        FakeRegistryClient::new(
            Registered {
                id: "x".into(),
                version: 1,
            },
            RemoteStatus::Approved,
        )
        .with_last_versions(answers)
    }

    #[tokio::test]
    async fn a_restart_waits_out_the_rest_of_the_interval() {
        let s = [brief("a")];
        let last = LastRuns::read(&registry(vec![Ok(Some(NOW - 23 * HOUR))]), &s, NOW).await;
        assert!(last.due(&s, DAY, NOW).is_empty(), "ran 23 hours ago");
        assert_eq!(last.next_wait(&s, DAY, NOW), Duration::from_secs(3600));
        assert_eq!(last.due(&s, DAY, NOW + HOUR).len(), 1, "due on the day");
    }

    #[tokio::test]
    async fn a_lineage_never_written_or_long_overdue_runs_at_once() {
        let s = [brief("new"), brief("old")];
        let last = LastRuns::read(
            &registry(vec![Ok(None), Ok(Some(NOW - 50 * HOUR))]),
            &s,
            NOW,
        )
        .await;
        assert_eq!(last.due(&s, DAY, NOW).len(), 2);
        assert_eq!(last.next_wait(&s, DAY, NOW), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn an_unanswering_registry_is_waited_for_not_run_past() {
        let down = || Err(RegistryError::Status(503, "starting".into()));
        let s = [brief("a")];
        let client = registry(vec![down(), down(), Ok(Some(NOW - HOUR))]);
        let started = tokio::time::Instant::now();
        let last = LastRuns::read(&client, &s, NOW).await;
        assert_eq!(started.elapsed(), READ_RETRY * 3, "15s, then 30s");
        assert!(last.due(&s, DAY, NOW).is_empty());
    }

    #[test]
    fn an_attempt_counts_even_if_it_registered_nothing_and_only_for_its_brief() {
        let s = [brief("a"), brief("b")];
        let mut last = LastRuns::default();
        last.ran(&s[0], NOW);
        let due = last.due(&s, DAY, NOW + HOUR);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].strategy_id.as_deref(), Some("b"));
        last.ran(&s[1], NOW + HOUR);
        assert_eq!(
            last.next_wait(&s, DAY, NOW + HOUR),
            DAY - Duration::from_secs(3600)
        );
    }

    #[tokio::test]
    async fn a_registry_clock_ahead_of_ours_costs_at_most_one_interval() {
        let s = [brief("a")];
        let last = LastRuns::read(&registry(vec![Ok(Some(NOW + 90 * HOUR))]), &s, NOW).await;
        assert_eq!(last.next_wait(&s, DAY, NOW), DAY);
    }

    #[test]
    fn an_empty_schedule_waits_the_interval_rather_than_spinning() {
        assert_eq!(LastRuns::default().next_wait(&[], DAY, NOW), DAY);
    }
}
