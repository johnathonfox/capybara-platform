//! Factory staleness: the one signal that distinguishes a DEAD factory from an
//! IDLE one.
//!
//! On 2026-08-20 the factory stopped producing and was not noticed for 20 days.
//! Every signal that would have shown it already existed and none was consumed:
//! `factory_briefs_total{outcome="error"}` counted ~2,880 errors, every cycle
//! logged `CycleStats { approved: 0, ..., error: 6 }`, and the pod stayed 1/1
//! throughout. There is no Prometheus in this cluster, no ServiceMonitor and no
//! alerting rules, so a counter nobody scrapes is not an alarm.
//!
//! What this adds is a state that is CHEAP TO ASK FOR: `GET /factory/health`
//! answers **503** when the factory has not produced a promotion within
//! `FACTORY_STALE_AFTER_SECS`, so `curl -fsS .../factory/health` is a complete
//! check for a human, a cron, or CI — no scraper required.
//!
//! **Productive means a promotion was WRITTEN**, i.e. `approved + rejected > 0`.
//! A rejected spec is a healthy factory: the pipeline ran and the gate said no.
//! `error`, `skipped` and `dry_run` are explicitly NOT productive — the
//! 20-day outage was `error: 6` every cycle, which is exactly the shape this
//! must catch.
//!
//! **Deliberately NOT wired to readiness.** Making the pod unready on a stale
//! factory would fail `kubectl rollout status` and so turn a dead factory into
//! a failed deploy — the same class of mistake as arming reconcile without
//! credentials. A dead factory must never take the deployment down with it.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

use serde::Serialize;

use crate::factory::schedule::CycleStats;

/// Default grace: twice the schedule interval, so one missed cycle is not an
/// alarm but two consecutive ones are. Floored so a very short test interval
/// cannot produce an alarm that fires during a single slow cycle.
const MIN_STALE_AFTER_SECS: u64 = 900;

pub struct FactoryHealth {
    /// Unix seconds of the last cycle that WROTE a promotion. Zero means
    /// "never, this process" — see `seconds_since`, which then measures from
    /// process start so a fresh boot is not instantly stale.
    last_productive: AtomicI64,
    started: i64,
    stale_after_secs: i64,
    /// Edge-trigger, so a stale factory logs once on the way in and once on the
    /// way out rather than every cycle forever.
    was_stale: AtomicBool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct FactoryHealthStatus {
    pub stale: bool,
    pub seconds_since_productive: i64,
    pub stale_after_secs: i64,
    /// `false` until this process has written one — the age is then measured
    /// from process start, which is why a just-booted pod reads healthy.
    pub produced_this_process: bool,
}

impl FactoryHealth {
    /// `interval` is the scheduler's own gap; the default threshold is twice it
    /// so a single slow or unlucky cycle is not an alarm.
    pub fn new(interval: Duration, now_unix_secs: i64) -> Self {
        let default = (interval.as_secs().saturating_mul(2)).max(MIN_STALE_AFTER_SECS);
        let configured: u64 = common::config::env_parse("FACTORY_STALE_AFTER_SECS", default);
        Self {
            last_productive: AtomicI64::new(0),
            started: now_unix_secs,
            stale_after_secs: configured.max(MIN_STALE_AFTER_SECS) as i64,
            was_stale: AtomicBool::new(false),
        }
    }

    /// Fold one finished cycle in. Logs on the STALE/RECOVERED edges only.
    pub fn record_cycle(&self, stats: &CycleStats, now_unix_secs: i64) {
        let produced = stats.approved + stats.rejected > 0;
        if produced {
            self.last_productive.store(now_unix_secs, Ordering::Relaxed);
        }
        let status = self.status(now_unix_secs);
        let previously = self.was_stale.swap(status.stale, Ordering::Relaxed);
        match (previously, status.stale) {
            (false, true) => tracing::error!(
                seconds_since_productive = status.seconds_since_productive,
                stale_after_secs = status.stale_after_secs,
                approved = stats.approved,
                rejected = stats.rejected,
                error = stats.error,
                skipped = stats.skipped,
                "factory STALE: no promotion written within the threshold"
            ),
            (true, false) => tracing::info!("factory recovered: a promotion was written again"),
            _ => {}
        }
        metrics::gauge!("factory_seconds_since_last_promotion")
            .set(status.seconds_since_productive as f64);
        metrics::gauge!("factory_stale").set(if status.stale { 1.0 } else { 0.0 });
    }

    pub fn status(&self, now_unix_secs: i64) -> FactoryHealthStatus {
        let last = self.last_productive.load(Ordering::Relaxed);
        let produced_this_process = last != 0;
        // Never-produced measures from process start, so a fresh pod is healthy
        // for one grace window rather than alarming the instant it boots.
        let since = now_unix_secs.saturating_sub(if produced_this_process {
            last
        } else {
            self.started
        });
        FactoryHealthStatus {
            stale: since > self.stale_after_secs,
            seconds_since_productive: since.max(0),
            stale_after_secs: self.stale_after_secs,
            produced_this_process,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(approved: u32, rejected: u32, error: u32) -> CycleStats {
        CycleStats {
            approved,
            rejected,
            dry_run: 0,
            error,
            skipped: 0,
        }
    }

    fn health(now: i64) -> FactoryHealth {
        let mut h = FactoryHealth::new(Duration::from_secs(3600), now);
        // Pin the threshold rather than depend on process env in a test.
        h.stale_after_secs = 7200;
        h
    }

    #[test]
    fn a_fresh_process_is_not_stale_before_the_grace_window_elapses() {
        let h = health(1_000);
        assert!(!h.status(1_000).stale);
        assert!(!h.status(1_000 + 7200).stale);
        assert!(!h.status(1_000).produced_this_process);
    }

    #[test]
    fn a_process_that_never_produces_goes_stale_after_the_window() {
        let h = health(1_000);
        let s = h.status(1_000 + 7201);
        assert!(s.stale, "a factory that has produced nothing must alarm");
        assert_eq!(s.seconds_since_productive, 7201);
    }

    /// THE regression this exists for: the 2026-08-20 outage was every brief
    /// erroring, cycle after cycle, with the pod healthy throughout.
    #[test]
    fn cycles_that_only_error_are_not_productive_and_go_stale() {
        let h = health(0);
        for tick in 1..=3 {
            h.record_cycle(&stats(0, 0, 6), tick * 3600);
        }
        let s = h.status(3 * 3600);
        assert!(s.stale, "all-error cycles must never count as productive");
        assert!(!s.produced_this_process);
    }

    /// A rejected spec is a HEALTHY factory — the pipeline ran and the gate
    /// said no. Only an absence of promotions is the failure.
    #[test]
    fn a_cycle_of_pure_rejections_is_productive() {
        let h = health(0);
        h.record_cycle(&stats(0, 6, 0), 3600);
        let s = h.status(3600);
        assert!(!s.stale);
        assert!(s.produced_this_process);
        assert_eq!(s.seconds_since_productive, 0);
    }

    #[test]
    fn dry_run_and_skipped_do_not_count_as_productive() {
        let h = health(0);
        let only_dry = CycleStats {
            approved: 0,
            rejected: 0,
            dry_run: 6,
            error: 0,
            skipped: 3,
        };
        h.record_cycle(&only_dry, 3600);
        assert!(!h.status(3600).produced_this_process);
        assert!(h.status(7300).stale);
    }

    #[test]
    fn producing_again_clears_the_stale_state() {
        let h = health(0);
        h.record_cycle(&stats(0, 0, 6), 7300);
        assert!(h.status(7300).stale);
        h.record_cycle(&stats(1, 5, 0), 7400);
        let s = h.status(7400);
        assert!(!s.stale, "a productive cycle must clear the alarm");
        assert_eq!(s.seconds_since_productive, 0);
    }

    #[test]
    fn the_threshold_never_drops_below_the_floor() {
        let h = FactoryHealth::new(Duration::from_secs(1), 0);
        assert!(
            h.stale_after_secs >= MIN_STALE_AFTER_SECS as i64,
            "a tiny interval must not produce a hair-trigger alarm"
        );
    }
}
