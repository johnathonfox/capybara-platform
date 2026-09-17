//! Let work that must not be interrupted finish before the process exits.
//!
//! `common::server`'s signal handler stops the HTTP server, and axum's graceful
//! shutdown already lets an in-flight *request handler* run to completion. That
//! covers the operator's order path, which is a request from end to end.
//!
//! It does not cover a detached task. core-api arms protection on a fill from
//! the OMS consume loop, sweeps pending submissions on a timer, and flattens
//! from `/admin/panic` in a `tokio::spawn` deliberately detached from its
//! response future — all outside any request. bot-runtime submits from its bar
//! loop. Those are the paths where "the process exited mid-submit" means an
//! order exists at the broker that this system has no record of.
//!
//! # The unit is submit *and* record, not the vendor call
//!
//! Guarding the HTTP call to Alpaca alone would be worse than useless: the
//! dangerous window does not close when Alpaca answers, it closes when the
//! answer is persisted. Exiting between the two produces exactly the orphan the
//! drain exists to prevent. So a [`Critical`] is held across the whole unit.
//!
//! # Bounded, and honest when it fails
//!
//! The drain is bounded well inside Kubernetes' `terminationGracePeriodSeconds`
//! (30s), because overrunning it converts a graceful drain into a SIGKILL at an
//! arbitrary point — the very thing being avoided. A drain that times out is
//! logged at error with the number of sections still outstanding, never
//! silently.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Ceiling on concurrent critical sections. Far above anything this platform
/// does — one operator, one broker account — and it exists only so the drain
/// can be expressed as "acquire every permit", which is race-free in a way a
/// counter plus a notification is not.
const MAX_CRITICAL: u32 = 1024;

/// How long to wait for in-flight critical sections. Comfortably inside the 30s
/// grace period: the drain must finish *and* leave room for the process to
/// actually exit, or the SIGKILL lands mid-section anyway.
pub const DEFAULT_DRAIN: Duration = Duration::from_secs(20);

/// What a drain attempt found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrainOutcome {
    /// Nothing was in flight.
    Idle,
    /// Sections were in flight and all of them finished.
    Drained,
    /// The deadline passed with work still running. The process is about to
    /// exit anyway; this says how much was cut off.
    TimedOut { outstanding: u32 },
}

/// A unit of work that must run to completion. Hold it across submit *and*
/// record; drop it when the unit is durably finished.
///
/// Deliberately not `Clone`: a clone would be a second claim on one unit, and
/// the drain would then be waiting on a section nobody is running.
pub struct Critical {
    _permit: OwnedSemaphorePermit,
}

/// The registry of in-flight critical sections for one process.
pub struct Drain {
    stopping: AtomicBool,
    permits: Arc<Semaphore>,
}

impl Default for Drain {
    fn default() -> Self {
        Self::new()
    }
}

impl Drain {
    pub fn new() -> Self {
        Self {
            stopping: AtomicBool::new(false),
            permits: Arc::new(Semaphore::new(MAX_CRITICAL as usize)),
        }
    }

    /// True once shutdown has begun. Loops should check this and stop starting
    /// new units — the drain waits for what is running, not for a loop that
    /// keeps finding more to do.
    pub fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }

    /// Mark the process as shutting down. Idempotent.
    pub fn begin(&self) {
        self.stopping.store(true, Ordering::SeqCst);
    }

    /// Claim a critical section, waiting if [`MAX_CRITICAL`] are somehow
    /// already running.
    ///
    /// This **always succeeds, even while stopping**, and that is deliberate.
    /// Refusing would mean declining to arm protection on a fill that arrived
    /// during shutdown, leaving a live position unguarded — CLAUDE.md principle
    /// 6 has no shutdown exemption. Deciding *not to start* is the caller's job
    /// via [`Drain::is_stopping`]; this type's job is only to see that what did
    /// start gets to finish.
    pub async fn critical(&self) -> Critical {
        let permit = Arc::clone(&self.permits)
            .acquire_owned()
            .await
            .expect("the drain semaphore is never closed");
        Critical { _permit: permit }
    }

    /// Number of critical sections currently held.
    pub fn outstanding(&self) -> u32 {
        MAX_CRITICAL - self.permits.available_permits() as u32
    }

    /// Begin shutdown and wait for in-flight sections: [`Drain::begin`] then
    /// [`Drain::drain`]. The form for a process that decides to end ITSELF.
    pub async fn stop(&self, timeout: Duration) -> DrainOutcome {
        self.begin();
        self.drain(timeout).await
    }

    /// Wait for every in-flight critical section to finish, or `timeout`.
    pub async fn drain(&self, timeout: Duration) -> DrainOutcome {
        if self.outstanding() == 0 {
            return DrainOutcome::Idle;
        }
        // Acquiring every permit is only possible once every Critical has been
        // dropped, so there is no window between "checked the count" and
        // "started waiting" for a new section to slip through unseen.
        let all = Arc::clone(&self.permits).acquire_many_owned(MAX_CRITICAL);
        match tokio::time::timeout(timeout, all).await {
            Ok(Ok(_permits)) => DrainOutcome::Drained,
            Ok(Err(_)) => DrainOutcome::Drained, // closed; nothing can be running
            Err(_) => DrainOutcome::TimedOut {
                outstanding: self.outstanding(),
            },
        }
    }
}

fn global() -> &'static Drain {
    static GLOBAL: OnceLock<Drain> = OnceLock::new();
    GLOBAL.get_or_init(Drain::new)
}

/// Claim a process-wide critical section. See [`Drain::critical`].
pub async fn critical() -> Critical {
    global().critical().await
}

/// True once the process has been asked to stop. See [`Drain::is_stopping`].
pub fn is_stopping() -> bool {
    global().is_stopping()
}

/// Mark the process as shutting down. Called by `common::server`'s signal
/// handler; services should not need to call it.
pub fn begin() {
    global().begin()
}

/// How long the drain may take, from `SHUTDOWN_DRAIN_SECS`.
///
/// It must stay under `terminationGracePeriodSeconds` (30s by default) with
/// room to spare: a drain that outlives the grace period is not a drain, it is
/// a SIGKILL landing in the middle of one.
pub fn drain_budget() -> Duration {
    let secs = crate::config::env_parse("SHUTDOWN_DRAIN_SECS", DEFAULT_DRAIN.as_secs());
    Duration::from_secs(secs)
}

/// End the process's work from INSIDE it: mark it stopping, then drain the
/// process-wide registry within [`drain_budget`], logging the outcome.
///
/// The signal handler does exactly this for SIGTERM. A process that exits for
/// its own reasons -- bot-runtime when its active version moves -- must do it
/// too before `std::process::exit`, which runs no destructors and waits for
/// nothing: exiting straight away cut an Exit between cancelling a position's
/// stop and closing it (#107).
pub async fn stop(service: &'static str) -> DrainOutcome {
    begin();
    drain(service, drain_budget()).await
}

/// Drain the process-wide registry, logging the outcome. Called by
/// `common::server` once the HTTP server has stopped.
pub async fn drain(service: &'static str, timeout: Duration) -> DrainOutcome {
    let outcome = global().drain(timeout).await;
    match outcome {
        DrainOutcome::Idle => {}
        DrainOutcome::Drained => {
            tracing::info!(service, "in-flight critical sections drained")
        }
        DrainOutcome::TimedOut { outstanding } => tracing::error!(
            service,
            outstanding,
            timeout_secs = timeout.as_secs(),
            "drain deadline passed with work still in flight; exiting anyway. \
             An order may have reached the broker without being recorded — the \
             reconcile sweep is what resolves that on the next start"
        ),
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_idle_registry_drains_immediately() {
        let d = Drain::new();
        assert_eq!(d.drain(Duration::from_secs(5)).await, DrainOutcome::Idle);
    }

    #[tokio::test]
    async fn a_held_section_is_waited_for() {
        let d = Arc::new(Drain::new());
        let held = d.critical().await;
        assert_eq!(d.outstanding(), 1);

        let releaser = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            drop(held);
        });

        assert_eq!(
            d.drain(Duration::from_secs(5)).await,
            DrainOutcome::Drained,
            "the drain must not return until the section is dropped"
        );
        assert_eq!(d.outstanding(), 0);
        releaser.await.unwrap();
    }

    /// The failure that must never be silent. A section that outlives the
    /// deadline is reported with a count, because the process exits regardless
    /// and somebody has to be able to tell that it did.
    #[tokio::test]
    async fn an_overrunning_section_times_out_and_reports_a_count() {
        let d = Drain::new();
        let _held_one = d.critical().await;
        let _held_two = d.critical().await;

        assert_eq!(
            d.drain(Duration::from_millis(20)).await,
            DrainOutcome::TimedOut { outstanding: 2 }
        );
    }

    /// Principle 6 has no shutdown exemption: a fill arriving mid-drain must
    /// still be allowed to arm its protection. Declining to start is the
    /// caller's decision, made with `is_stopping`, not this type's.
    #[tokio::test]
    async fn a_section_may_still_be_claimed_while_stopping() {
        let d = Drain::new();
        d.begin();
        assert!(d.is_stopping());

        let _late = d.critical().await;
        assert_eq!(d.outstanding(), 1, "stopping must not refuse the claim");
    }

    #[tokio::test]
    async fn stop_marks_stopping_and_waits_for_a_held_section() {
        let d = Arc::new(Drain::new());
        let held = d.critical().await;
        let stopper = tokio::spawn({
            let d = Arc::clone(&d);
            async move { d.stop(Duration::from_secs(5)).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(d.is_stopping());
        assert!(
            !stopper.is_finished(),
            "stop must wait for the held section"
        );
        drop(held);
        assert_eq!(stopper.await.unwrap(), DrainOutcome::Drained);
    }

    #[tokio::test]
    async fn dropping_a_section_releases_it() {
        let d = Drain::new();
        {
            let _held = d.critical().await;
            assert_eq!(d.outstanding(), 1);
        }
        assert_eq!(d.outstanding(), 0);
    }
}
