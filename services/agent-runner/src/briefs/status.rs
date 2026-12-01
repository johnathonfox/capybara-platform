//! `GET /briefs/worker`: what the brief worker is doing, from the worker
//! itself (`contracts::brief_ops::BriefWorkerReport`), shaped like the idea
//! worker's report (`ideas::status`). core-api passes it through to the UI.
//!
//! Facts about this process only, relative to `started_at_ns`: counts reset
//! on a restart. No URL, key or prompt text: a failure is a `run_error`
//! class.

use std::sync::{Arc, Mutex};

use axum::{extract::State, routing::get, Json, Router};
use contracts::brief_ops::{kind, worker_state, BriefWorkerReport, CurrentBriefRun};
use contracts::feeds::exit;
use contracts::idea_ops::{claim, ModelsByTier};

use crate::ideas::status::ProviderFacts;

pub struct BriefWorkerBoard {
    report: Mutex<BriefWorkerReport>,
}

fn blank(started_at_ns: i64, enabled: bool, state: &str) -> BriefWorkerReport {
    BriefWorkerReport {
        kind: kind::BRIEF_WORKER.into(),
        generated_at_ns: started_at_ns,
        started_at_ns,
        enabled,
        state: state.into(),
        flag: None,
        provider: None,
        live: None,
        models_by_tier: None,
        run_cap_usd: None,
        poll_secs: None,
        stale_after_secs: None,
        stalled: false,
        last_claim: None,
        last_claim_at_ns: None,
        current: None,
        last_finished_at_ns: None,
        last_error_class: None,
        last_error_at_ns: None,
        last_step_error_at_ns: None,
        exit: None,
        stop_reason: None,
        runs_reported: 0,
        runs_failed: 0,
    }
}

impl BriefWorkerBoard {
    pub fn disabled(flag: &str, started_at_ns: i64) -> Arc<Self> {
        let mut r = blank(started_at_ns, false, worker_state::DISABLED);
        r.flag = Some(flag.into());
        Arc::new(Self {
            report: Mutex::new(r),
        })
    }

    pub fn starting(
        started_at_ns: i64,
        poll_secs: u64,
        stale_after_secs: u64,
        run_cap_usd: &rust_decimal::Decimal,
    ) -> Arc<Self> {
        let mut r = blank(started_at_ns, true, worker_state::STARTING);
        r.poll_secs = Some(poll_secs);
        r.stale_after_secs = Some(stale_after_secs);
        r.run_cap_usd = Some(run_cap_usd.to_string());
        Arc::new(Self {
            report: Mutex::new(r),
        })
    }

    fn with<T>(&self, f: impl FnOnce(&mut BriefWorkerReport) -> T) -> T {
        f(&mut self.report.lock().unwrap_or_else(|p| p.into_inner()))
    }

    pub fn armed(&self, facts: &ProviderFacts) {
        self.with(|r| {
            r.provider = Some(facts.provider.into());
            r.live = Some(facts.live);
            r.models_by_tier = Some(ModelsByTier {
                frontier: Some(facts.frontier.clone()),
                cheap: Some(facts.cheap.clone()),
            });
        });
    }

    pub fn claimed_nothing(&self, now_ns: i64) {
        self.with(|r| {
            r.state = worker_state::IDLE.into();
            r.last_claim = Some(claim::NOTHING.into());
            r.last_claim_at_ns = Some(now_ns);
            r.current = None;
        });
    }

    pub fn claimed_budget_exhausted(&self, now_ns: i64) {
        self.with(|r| {
            r.state = worker_state::PAUSED_BUDGET.into();
            r.last_claim = Some(claim::BUDGET_EXHAUSTED.into());
            r.last_claim_at_ns = Some(now_ns);
            r.current = None;
        });
    }

    pub fn authoring(
        &self,
        now_ns: i64,
        run_id: i64,
        brief_id: &str,
        instrument_id: &str,
        strategy_id: &str,
    ) {
        self.with(|r| {
            r.state = worker_state::AUTHORING.into();
            r.last_claim = Some(claim::WORK.into());
            r.last_claim_at_ns = Some(now_ns);
            r.current = Some(CurrentBriefRun {
                run_id,
                brief_id: brief_id.into(),
                instrument_id: instrument_id.into(),
                strategy_id: strategy_id.into(),
                stage: worker_state::AUTHORING.into(),
                version: None,
                started_at_ns: now_ns,
            });
        });
    }

    /// The spec is registered as `version`; core-api's gate is judging it.
    pub fn verifying(&self, version: i32) {
        self.with(|r| {
            r.state = worker_state::VERIFYING.into();
            if let Some(c) = r.current.as_mut() {
                c.stage = worker_state::VERIFYING.into();
                c.version = Some(version);
            }
        });
    }

    /// A run was reported to core-api; `failed` is its `run_error` class.
    pub fn finished(&self, now_ns: i64, failed: Option<&str>) {
        self.with(|r| {
            r.state = worker_state::IDLE.into();
            r.current = None;
            r.last_finished_at_ns = Some(now_ns);
            r.runs_reported += 1;
            if let Some(class) = failed {
                r.runs_failed += 1;
                r.last_error_class = Some(class.into());
                r.last_error_at_ns = Some(now_ns);
            }
        });
    }

    /// A step failed before it could report (core-api unreachable or
    /// erroring); the loop retries next poll.
    pub fn retrying(&self, now_ns: i64) {
        self.with(|r| {
            r.state = worker_state::RETRYING.into();
            if r.current.take().is_none() {
                r.last_claim = Some(claim::ERROR.into());
            }
            r.last_claim_at_ns = Some(now_ns);
            // A step error, not a run's: it leaves the last run's verdict
            // standing (one unreachable poll during a deploy said nothing
            // about the provider). core-api's own health is its own alert.
            r.last_step_error_at_ns = Some(now_ns);
        });
    }

    pub fn stop_reason(&self, reason: &str) {
        self.with(|r| r.stop_reason = Some(reason.into()));
    }

    fn stopped(&self, how: &str) {
        self.with(|r| {
            r.state = worker_state::STOPPED.into();
            r.exit = Some(how.into());
            r.current = None;
        });
    }

    /// The report as of `now_ns`. A polling state with no activity for
    /// `stale_after_secs` is a loop that stopped polling while its task
    /// lives; authoring and verifying are never "not polling".
    pub fn snapshot(&self, now_ns: i64) -> BriefWorkerReport {
        self.with(|r| {
            let mut out = r.clone();
            out.generated_at_ns = now_ns;
            let polling = [
                worker_state::STARTING,
                worker_state::IDLE,
                worker_state::PAUSED_BUDGET,
                worker_state::RETRYING,
            ]
            .contains(&out.state.as_str());
            out.stalled = match out.stale_after_secs {
                Some(secs) if polling => {
                    let since = [out.last_claim_at_ns, out.last_finished_at_ns]
                        .into_iter()
                        .flatten()
                        .max()
                        .unwrap_or(out.started_at_ns);
                    now_ns.saturating_sub(since) > (secs as i64).saturating_mul(1_000_000_000)
                }
                _ => false,
            };
            out
        })
    }
}

/// Moved into the worker task; on drop it marks the worker stopped.
pub struct ExitGuard {
    board: Arc<BriefWorkerBoard>,
    failed: bool,
}

impl ExitGuard {
    pub fn new(board: Arc<BriefWorkerBoard>) -> Self {
        metrics::gauge!("brief_worker_running").set(1.0);
        Self {
            board,
            failed: false,
        }
    }

    pub fn failed(&mut self) {
        self.failed = true;
    }
}

impl Drop for ExitGuard {
    fn drop(&mut self) {
        let how = if std::thread::panicking() {
            exit::PANICKED
        } else if self.failed {
            exit::FAILED
        } else {
            exit::RETURNED
        };
        self.board.stopped(how);
        metrics::gauge!("brief_worker_running").set(0.0);
    }
}

pub fn router(board: Arc<BriefWorkerBoard>) -> Router {
    Router::new()
        .route("/briefs/worker", get(report))
        .with_state(board)
}

async fn report(State(board): State<Arc<BriefWorkerBoard>>) -> Json<BriefWorkerReport> {
    Json(board.snapshot(common::time::now_unix_ns()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::brief_ops::run_error;
    use rust_decimal::Decimal;

    const S: i64 = 1_000_000_000;

    fn board() -> Arc<BriefWorkerBoard> {
        BriefWorkerBoard::starting(100 * S, 15, 75, &Decimal::new(2, 0))
    }

    #[test]
    fn disabled_names_its_flag() {
        let r = BriefWorkerBoard::disabled("BRIEF_WORKER_ENABLED", 0).snapshot(10_000 * S);
        assert_eq!(
            (r.kind.as_str(), r.state.as_str()),
            (kind::BRIEF_WORKER, worker_state::DISABLED)
        );
        assert_eq!(r.flag.as_deref(), Some("BRIEF_WORKER_ENABLED"));
        assert!(!r.enabled && !r.stalled);
    }

    #[test]
    fn a_run_goes_authoring_then_verifying_then_idle() {
        let b = board();
        b.authoring(101 * S, 7, "brief_x", "MSFT.US", "msft-us-1a2b");
        let r = b.snapshot(102 * S);
        assert_eq!(r.state, worker_state::AUTHORING);
        let c = r.current.unwrap();
        assert_eq!(
            (c.stage.as_str(), c.version),
            (worker_state::AUTHORING, None)
        );
        b.verifying(3);
        let r = b.snapshot(5_000 * S);
        assert_eq!(r.state, worker_state::VERIFYING);
        assert_eq!(r.current.unwrap().version, Some(3));
        assert!(!r.stalled, "a run in progress is never stalled");
        b.finished(5_001 * S, Some(run_error::INVALID_SPEC));
        let r = b.snapshot(5_002 * S);
        assert_eq!(r.state, worker_state::IDLE);
        assert!(r.current.is_none());
        assert_eq!((r.runs_reported, r.runs_failed), (1, 1));
        assert!(b.snapshot(5_077 * S).stalled);
    }

    #[test]
    fn the_guard_marks_a_failed_start_stopped_with_its_reason() {
        let b = board();
        b.stop_reason(contracts::brief_ops::stop_reason::REGISTRY_SUBMIT_DISARMED);
        let mut g = ExitGuard::new(b.clone());
        g.failed();
        drop(g);
        let r = b.snapshot(0);
        assert_eq!(r.state, worker_state::STOPPED);
        assert_eq!(r.exit.as_deref(), Some(exit::FAILED));
        assert_eq!(r.stop_reason.as_deref(), Some("registry_submit_disarmed"));
    }

    #[tokio::test]
    async fn the_route_serves_the_contract() {
        let Json(r) = report(State(board())).await;
        let json = serde_json::to_string(&r).unwrap();
        let back: BriefWorkerReport = serde_json::from_str(&json).unwrap();
        assert_eq!(back.kind, kind::BRIEF_WORKER);
        assert!(!json.contains("http"), "no URL in a report: {json}");
    }
}
