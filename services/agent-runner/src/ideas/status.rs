//! `GET /ideas/worker` (UI gaps #69, #74): what the committee worker is doing,
//! from the worker itself (`contracts::idea_ops::IdeaWorkerReport`).
//!
//! The worker runs in a spawned task, so before this a worker that stopped
//! (a provider that would not build, a panic) left the pod `/readyz` 200 and
//! nothing anywhere said it had ended. Now every transition is recorded here
//! and an [`ExitGuard`] in the task marks it stopped however it ends.
//!
//! Facts about this process only, relative to `started_at_ns`: counts reset
//! on a restart, and the report says when that was. No URL, key or model
//! text: a failure is a `run_error` class.

use std::sync::{Arc, Mutex};

use axum::{extract::State, routing::get, Json, Router};
use contracts::feeds::exit;
use contracts::idea_ops::{claim, kind, worker_state, CurrentRun, IdeaWorkerReport, ModelsByTier};

/// What the worker's provider is, captured when its router is built (the
/// router wraps it, so it is read before wrapping).
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderFacts {
    pub provider: &'static str,
    pub live: bool,
    pub frontier: String,
    pub cheap: String,
}

impl ProviderFacts {
    pub fn of(p: &llm::AnyProvider) -> Self {
        Self {
            provider: p.provider_id(),
            live: p.is_live(),
            frontier: p.model_for_tier(llm::Tier::Frontier),
            cheap: p.model_for_tier(llm::Tier::Cheap),
        }
    }
}

/// The worker's report, updated by the worker loop and read by the route.
pub struct WorkerBoard {
    report: Mutex<IdeaWorkerReport>,
}

fn blank(started_at_ns: i64, enabled: bool, state: &str) -> IdeaWorkerReport {
    IdeaWorkerReport {
        kind: kind::IDEA_WORKER.into(),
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

impl WorkerBoard {
    /// The flag is off: nothing will ever run in this process.
    pub fn disabled(flag: &str, started_at_ns: i64) -> Arc<Self> {
        let mut r = blank(started_at_ns, false, worker_state::DISABLED);
        r.flag = Some(flag.into());
        Arc::new(Self {
            report: Mutex::new(r),
        })
    }

    /// Spawned, before its router is built.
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

    fn with<T>(&self, f: impl FnOnce(&mut IdeaWorkerReport) -> T) -> T {
        f(&mut self.report.lock().unwrap_or_else(|p| p.into_inner()))
    }

    /// The router was built: which provider, and whether it spends money.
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

    pub fn analyzing(&self, now_ns: i64, run_id: i64, idea_id: &str, symbol: &str) {
        self.with(|r| {
            r.state = worker_state::ANALYZING.into();
            r.last_claim = Some(claim::WORK.into());
            r.last_claim_at_ns = Some(now_ns);
            r.current = Some(CurrentRun {
                run_id,
                idea_id: idea_id.into(),
                symbol: symbol.into(),
                started_at_ns: now_ns,
            });
        });
    }

    /// A run was reported to core-api: `failed` carries its `run_error` class
    /// when the committee failed.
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
    /// erroring); the loop retries next poll. Counts as the last claim time,
    /// so a loop that keeps trying is not read as stalled.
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

    /// Why the worker could not start, before its task ends.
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

    /// The report as of `now_ns`. `stalled` is decided here, on this clock:
    /// a polling state whose last claim (or start) is older than
    /// `stale_after_secs` is a loop that stopped polling while the task lives.
    pub fn snapshot(&self, now_ns: i64) -> IdeaWorkerReport {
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
                    // From the loop's latest activity: a long run that just
                    // finished is followed by a poll's sleep, not a stall.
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

/// Moved into the worker task. On drop it marks the worker stopped:
/// `panicked` while unwinding, `failed` when the task reported an error,
/// else `returned`. Same shape as feed-handlers' guard (gap #56).
pub struct ExitGuard {
    board: Arc<WorkerBoard>,
    failed: bool,
}

impl ExitGuard {
    pub fn new(board: Arc<WorkerBoard>) -> Self {
        metrics::gauge!("idea_worker_running").set(1.0);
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
        metrics::gauge!("idea_worker_running").set(0.0);
    }
}

pub fn router(board: Arc<WorkerBoard>) -> Router {
    Router::new()
        .route("/ideas/worker", get(report))
        .with_state(board)
}

async fn report(State(board): State<Arc<WorkerBoard>>) -> Json<IdeaWorkerReport> {
    Json(board.snapshot(common::time::now_unix_ns()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::idea_ops::run_error;
    use rust_decimal::Decimal;

    const S: i64 = 1_000_000_000;

    fn board() -> Arc<WorkerBoard> {
        WorkerBoard::starting(100 * S, 30, 120, &Decimal::new(2, 0))
    }

    #[test]
    fn disabled_names_its_flag_and_never_stalls() {
        let b = WorkerBoard::disabled("IDEA_WORKER_ENABLED", 0);
        let r = b.snapshot(10_000 * S);
        assert_eq!(r.kind, kind::IDEA_WORKER);
        assert_eq!(r.state, worker_state::DISABLED);
        assert_eq!(r.flag.as_deref(), Some("IDEA_WORKER_ENABLED"));
        assert!(!r.enabled && !r.stalled);
    }

    #[test]
    fn transitions_follow_the_claims() {
        let b = board();
        b.armed(&ProviderFacts {
            provider: "anthropic",
            live: true,
            frontier: "f".into(),
            cheap: "c".into(),
        });
        b.claimed_nothing(101 * S);
        let r = b.snapshot(102 * S);
        assert_eq!(r.state, worker_state::IDLE);
        assert_eq!(r.last_claim.as_deref(), Some(claim::NOTHING));
        assert_eq!(r.provider.as_deref(), Some("anthropic"));
        assert_eq!(r.run_cap_usd.as_deref(), Some("2"));

        b.claimed_budget_exhausted(103 * S);
        assert_eq!(b.snapshot(104 * S).state, worker_state::PAUSED_BUDGET);

        b.analyzing(105 * S, 7, "idea_x", "AAPL");
        let r = b.snapshot(106 * S);
        assert_eq!(r.state, worker_state::ANALYZING);
        assert_eq!(r.current.as_ref().map(|c| c.symbol.as_str()), Some("AAPL"));

        b.finished(107 * S, Some(run_error::THROTTLED));
        let r = b.snapshot(108 * S);
        assert_eq!(r.state, worker_state::IDLE);
        assert!(r.current.is_none());
        assert_eq!((r.runs_reported, r.runs_failed), (1, 1));
        assert_eq!(r.last_error_class.as_deref(), Some(run_error::THROTTLED));

        b.finished(109 * S, None);
        assert_eq!(b.snapshot(110 * S).runs_failed, 1);
    }

    #[test]
    fn a_failed_step_mid_run_clears_the_run_and_reads_retrying() {
        let b = board();
        b.analyzing(101 * S, 7, "idea_x", "AAPL");
        b.retrying(102 * S);
        let r = b.snapshot(103 * S);
        assert_eq!(r.state, worker_state::RETRYING);
        assert!(r.current.is_none());
        assert_eq!(
            r.last_claim.as_deref(),
            Some(claim::WORK),
            "the claim did happen"
        );
        assert_eq!(r.last_error_class, None, "a step error is not a run's");
        assert_eq!(r.last_step_error_at_ns, Some(102 * S));

        b.retrying(104 * S);
        assert_eq!(
            b.snapshot(105 * S).last_claim.as_deref(),
            Some(claim::ERROR)
        );
    }

    #[test]
    fn a_polling_state_past_its_bound_is_stalled_and_a_long_run_is_not() {
        let b = board();
        // Starting, never claimed: measured from start (100s), bound 120s.
        assert!(!b.snapshot(219 * S).stalled);
        assert!(b.snapshot(221 * S).stalled);
        b.claimed_nothing(300 * S);
        assert!(!b.snapshot(400 * S).stalled);
        assert!(b.snapshot(421 * S).stalled);
        // A run in progress is never "not polling", however long it takes.
        b.analyzing(500 * S, 1, "idea_x", "AAPL");
        assert!(!b.snapshot(5_000 * S).stalled);
        // Nor is the poll's sleep after a long run that failed; the bound
        // runs from the finish.
        b.finished(5_000 * S, Some(run_error::TRANSPORT));
        assert!(!b.snapshot(5_030 * S).stalled);
        assert!(b.snapshot(5_121 * S).stalled);
    }

    #[test]
    fn the_guard_marks_how_the_task_ended() {
        let b = board();
        drop(ExitGuard::new(b.clone()));
        assert_eq!(b.snapshot(0).exit.as_deref(), Some(exit::RETURNED));

        let b = board();
        b.stop_reason(contracts::idea_ops::stop_reason::PROVIDER_MISCONFIGURED);
        let mut g = ExitGuard::new(b.clone());
        g.failed();
        drop(g);
        let r = b.snapshot(0);
        assert_eq!(r.state, worker_state::STOPPED);
        assert_eq!(r.exit.as_deref(), Some(exit::FAILED));
        assert_eq!(r.stop_reason.as_deref(), Some("provider_misconfigured"));
        assert!(!r.stalled, "a stopped worker is stopped, not stalled");

        let b = board();
        let b2 = b.clone();
        let _ = std::panic::catch_unwind(move || {
            let _g = ExitGuard::new(b2);
            panic!("boom");
        });
        assert_eq!(b.snapshot(0).exit.as_deref(), Some(exit::PANICKED));
    }

    /// core-api classifies a stored run's error text with
    /// `classify_run_error`; this pins every variant's text to its class. The
    /// match has no wildcard, so a new `LlmError` variant fails to compile
    /// here until it is given a class.
    #[test]
    fn every_committee_error_text_classifies_to_its_class() {
        use crate::ideas::committee::CommitteeError;
        use contracts::idea_ops::{classify_run_error, run_outcome};
        use llm::LlmError;

        fn class_of(e: &LlmError) -> &'static str {
            match e {
                LlmError::Http(_) => run_error::TRANSPORT,
                LlmError::Status(..) => run_error::PROVIDER_STATUS,
                LlmError::Throttled => run_error::THROTTLED,
                LlmError::Parse(_) => run_error::PARSE,
                LlmError::EmptyResponse | LlmError::ReasoningOnly { .. } => {
                    run_error::EMPTY_RESPONSE
                }
                LlmError::Refused { .. } => run_error::REFUSED,
                LlmError::TokensExhausted { .. } => run_error::TOKENS_EXHAUSTED,
                LlmError::Misconfig(_) => run_error::MISCONFIGURED,
                LlmError::BudgetExceeded { .. } => run_error::RUN_CAP,
            }
        }
        let http = reqwest::Client::new()
            .get("not a url")
            .build()
            .expect_err("a builder error");
        let errors = vec![
            LlmError::Http(http),
            LlmError::Status(529, "overloaded".into()),
            LlmError::Throttled,
            LlmError::Parse("expected value".into()),
            LlmError::EmptyResponse,
            LlmError::ReasoningOnly {
                vendor: "deepseek",
                reasoning_chars: 12,
            },
            LlmError::Refused {
                category: Some("cyber".into()),
            },
            LlmError::Refused { category: None },
            LlmError::TokensExhausted { max_tokens: 2048 },
            LlmError::Misconfig("no key".into()),
            LlmError::BudgetExceeded {
                spent: Decimal::ONE,
                worst_case: Decimal::TWO,
                cap: Decimal::TWO,
            },
        ];
        let failed = Some(run_outcome::FAILED);
        for e in errors {
            let want = class_of(&e);
            let text = CommitteeError::from(e).to_string();
            assert_eq!(
                classify_run_error(failed, Some(&text)),
                Some(want),
                "{text}"
            );
        }
        let missing = CommitteeError::MissingPrompt("idea_bull".into()).to_string();
        assert_eq!(
            classify_run_error(failed, Some(&missing)),
            Some(run_error::MISSING_PROMPT)
        );
    }

    #[tokio::test]
    async fn the_route_serves_the_contract() {
        let b = board();
        let Json(r) = report(State(b)).await;
        let json = serde_json::to_string(&r).unwrap();
        let back: IdeaWorkerReport = serde_json::from_str(&json).unwrap();
        assert_eq!(back.kind, kind::IDEA_WORKER);
        assert_eq!(back.state, worker_state::STARTING);
        assert!(!json.contains("http"), "no URL in a report: {json}");
    }
}
