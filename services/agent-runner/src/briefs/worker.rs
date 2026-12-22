//! The brief worker (DECISIONS 22): claim a brief from core-api, author a
//! spec for it with the factory pipeline, register it and submit its
//! promotion exactly as the scheduled factory does, and report the version
//! and what the run cost. Off unless `BRIEF_WORKER_ENABLED=true`.
//!
//! What it never does: decide. core-api's promotion gate recomputes and
//! backtests the spec, and core-api reads its own record for the brief's
//! answer; the worker's local verdict is sent for comparison only.
//! Activation stays an admin's separate step.
//!
//! Spend is capped twice: per run by `BudgetedProvider` (`BRIEF_RUN_CAP_USD`,
//! default $2), and per day by core-api, which refuses a claim once the
//! day's spend plus every in-flight run's cap would pass its own cap.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use contracts::brief_ops::{run_error, stop_reason};
use contracts::spec::AnySpec;
use llm::{
    AnyProvider, BudgetConfig, BudgetedProvider, LlmError, Provider, Router, RouterConfig, Sleeper,
    TokioSleeper,
};
use promotion::report::PromotionReport;
use rust_decimal::Decimal;
use serde_json::json;

use super::client::{BriefsClient, ClaimOutcome, Claimed, ClientError, Failure, RunReport};
use super::recorder::RunRecorder;
use super::status::{BriefWorkerBoard, ExitGuard};
use crate::factory::bars::fetch_gate_window;
use crate::factory::{run_one_brief, FactoryError, FactoryScheduleConfig};
use crate::ideas::status::ProviderFacts;
use crate::pipeline::error::PipelineError;
use crate::pipeline::{roles, StrategyBrief};
use crate::promote::client::{Registered, RegistryClient, RegistryError, RemoteStatus};
use crate::promote::{HttpRegistryClient, PromoteConfig, PromoteError};
use crate::prompts::PromptStore;

#[derive(Debug, Clone)]
pub struct BriefWorkerConfig {
    pub core_api_url: String,
    pub service_token: String,
    pub poll: Duration,
    /// How often the lease is extended while a run is in flight; well inside
    /// core-api's `BRIEF_LEASE_SECS`.
    pub heartbeat: Duration,
    pub run_cap_usd: Decimal,
    pub stale_after: Duration,
    /// The gate's bar window: core-api's own `PROMOTION_BACKTEST_*` keys, so
    /// the bars checked here are the bars the gate will judge on.
    pub span: String,
    pub source: Option<i16>,
    pub lookback: Duration,
    pub min_bars: usize,
    /// How long a result or failure report is retried while core-api is
    /// unreachable; past it, the lease decides.
    pub report_retry_for: Duration,
}

/// The core-api client's per-request bound.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(30);

impl BriefWorkerConfig {
    /// `Ok(None)` when the worker is off (the base default).
    pub fn from_env() -> anyhow::Result<Option<Self>> {
        if !common::config::env_parse("BRIEF_WORKER_ENABLED", false) {
            return Ok(None);
        }
        let token = std::env::var("BOT_SERVICE_TOKEN")
            .ok()
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!("BRIEF_WORKER_ENABLED=true requires BOT_SERVICE_TOKEN")
            })?;
        let cap_raw = common::config::env_or("BRIEF_RUN_CAP_USD", "2");
        let run_cap_usd: Decimal = cap_raw
            .trim()
            .parse()
            .ok()
            .filter(|c: &Decimal| *c > Decimal::ZERO)
            .ok_or_else(|| {
                anyhow::anyhow!("BRIEF_RUN_CAP_USD={cap_raw:?} is not a positive decimal")
            })?;
        let poll = Duration::from_secs(common::config::env_parse("BRIEF_WORKER_POLL_SECS", 15));
        let default_stale = 2 * poll.as_secs() + CLIENT_TIMEOUT.as_secs();
        Ok(Some(Self {
            core_api_url: common::config::env_or("CORE_API_URL", "http://core-api:8080"),
            service_token: token,
            poll,
            heartbeat: Duration::from_secs(
                common::config::env_parse("BRIEF_HEARTBEAT_SECS", 60u64).max(1),
            ),
            run_cap_usd,
            stale_after: Duration::from_secs(common::config::env_parse(
                "BRIEF_WORKER_STALE_AFTER_SECS",
                default_stale,
            )),
            // The gate reads 1m bars (`backtest_gate`), whatever the
            // scheduled factory's FACTORY_BARS_SPAN says.
            span: "1m".into(),
            source: common::config::env_parse_opt("PROMOTION_BACKTEST_BAR_SOURCE"),
            lookback: Duration::from_secs(FactoryScheduleConfig::default_lookback_secs()),
            min_bars: common::config::env_parse("PROMOTION_BACKTEST_MIN_BARS", 500usize),
            report_retry_for: Duration::from_secs(120),
        }))
    }
}

/// The worker's provider stack: the env-selected provider, recorded per
/// call, behind a per-run cap.
pub type BriefProvider<P> = BudgetedProvider<RunRecorder<P>>;
pub type BriefRouter<P, S> = Router<BriefProvider<P>, S>;

/// Env prefix for the worker's own LLM settings: `BRIEF_LLM_PROVIDER`,
/// `BRIEF_LLM_LIVE_ENABLED`, `BRIEF_LLM_PRICE_*` and the token floors
/// override the shared `LLM_*` keys for brief runs only, so arming briefs on
/// a live provider moves neither the scheduled factory nor the idea worker.
/// The provider's model ids are scoped the same way
/// (`BRIEF_ANTHROPIC_MODEL_*` before `ANTHROPIC_MODEL_*`, BACKLOG `SB-3`).
pub const LLM_SCOPE: &str = "BRIEF_";

pub fn build_router(
    cfg: &BriefWorkerConfig,
) -> anyhow::Result<(BriefRouter<AnyProvider, TokioSleeper>, ProviderFacts)> {
    let provider = llm::provider_from_env_scoped(LLM_SCOPE)?;
    let facts = ProviderFacts::of(&provider);
    let mock = provider.mode_label() == "mock";
    let router_cfg = RouterConfig::from_env_scoped(LLM_SCOPE);
    let mut budget = BudgetConfig::from_router(&router_cfg, cfg.run_cap_usd);
    // Zero prices only for the mock provider, which spends nothing.
    budget.allow_zero_prices = mock;
    tracing::info!(
        mode = provider.mode_label(),
        frontier = %provider.model_for_tier(llm::Tier::Frontier),
        cheap = %provider.model_for_tier(llm::Tier::Cheap),
        cap_usd = %cfg.run_cap_usd,
        "brief worker: llm provider resolved"
    );
    Ok((
        Router::new(
            BudgetedProvider::new(RunRecorder::new(provider), budget)?,
            router_cfg,
            TokioSleeper,
        ),
        facts,
    ))
}

/// The prompts a run needs. Checked at start: a missing one would fail every
/// brief after the run had already paid for its earlier roles.
pub const PROMPTS: [&str; 6] = [
    roles::ANALYST,
    roles::DEBATE_BULL,
    roles::DEBATE_BEAR,
    roles::DEBATE_JUDGE,
    roles::ARCHITECT,
    roles::RISK_CRITIC,
];

/// A run's error as a `run_error` class, and whether another attempt could
/// end differently. A run stopped by its own cap is never retried.
pub fn classify(e: &FactoryError) -> Failure {
    let (class, retryable) = match e {
        FactoryError::Pipeline(PipelineError::Llm(l)) => llm_class(l),
        FactoryError::Pipeline(PipelineError::MissingPrompt(_)) => {
            (run_error::MISSING_PROMPT, false)
        }
        FactoryError::Pipeline(PipelineError::InvalidSpec(_)) => (run_error::INVALID_SPEC, true),
        FactoryError::Pipeline(PipelineError::LenientParse(_)) => (run_error::PARSE, true),
        FactoryError::Promote(PromoteError::Backtest(_)) => (run_error::BACKTEST, false),
        FactoryError::Promote(PromoteError::Misconfig(_)) => (run_error::MISCONFIGURED, false),
        FactoryError::Promote(PromoteError::Registry(r)) => match r {
            RegistryError::Status(s, _) if *s < 500 => (run_error::REGISTRY_REFUSED, false),
            RegistryError::SerializeSpec(_) => (run_error::INVALID_SPEC, false),
            RegistryError::Status(..) | RegistryError::Http(_) | RegistryError::Parse(_) => {
                (run_error::REGISTRY_UNREACHABLE, true)
            }
        },
        FactoryError::Bars(_) => (run_error::BARS_UNAVAILABLE, true),
        FactoryError::Schedule(_) => (run_error::OTHER, false),
    };
    Failure {
        reason: e.to_string(),
        class,
        retryable,
        budget: class == run_error::RUN_CAP,
    }
}

fn llm_class(e: &LlmError) -> (&'static str, bool) {
    match e {
        LlmError::Http(_) => (run_error::TRANSPORT, true),
        LlmError::Status(..) => (run_error::PROVIDER_STATUS, true),
        LlmError::Throttled => (run_error::THROTTLED, true),
        LlmError::Parse(_) => (run_error::PARSE, true),
        LlmError::EmptyResponse | LlmError::ReasoningOnly { .. } => {
            (run_error::EMPTY_RESPONSE, true)
        }
        LlmError::TokensExhausted { .. } => (run_error::TOKENS_EXHAUSTED, true),
        // The same input is declined again, and each attempt is billed.
        LlmError::Refused { .. } => (run_error::REFUSED, false),
        LlmError::Misconfig(_) => (run_error::MISCONFIGURED, false),
        LlmError::BudgetExceeded { .. } => (run_error::RUN_CAP, false),
    }
}

/// Send a report, retrying for `retry_for` while core-api is unreachable or
/// erroring. A 4xx is core-api's answer and is returned at once.
pub async fn deliver<T, F, Fut>(retry_for: Duration, what: &str, mut f: F) -> Result<T, ClientError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, ClientError>>,
{
    let deadline = tokio::time::Instant::now() + retry_for;
    let mut wait = Duration::from_secs(2);
    loop {
        match f().await {
            Err(e) if e.transient() && tokio::time::Instant::now() + wait < deadline => {
                tracing::warn!(error = %e, "brief worker: {what} not delivered; retrying");
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(Duration::from_secs(30));
            }
            other => return other,
        }
    }
}

/// Wraps the registry client: as soon as a version is registered, core-api
/// hears about it (`/registered`), so a run that dies after registering is
/// never authored again, and the board shows the run verifying. The version
/// is also kept here, so every failure report carries it, and core-api reads
/// the registry for one before it re-queues anything.
pub struct CheckpointingRegistry<'a, C: RegistryClient> {
    pub inner: &'a C,
    pub briefs: &'a BriefsClient,
    pub brief_id: &'a str,
    pub run_id: i64,
    pub board: &'a BriefWorkerBoard,
    pub retry_for: Duration,
    pub registered: Mutex<Option<Registered>>,
}

impl<C: RegistryClient> CheckpointingRegistry<'_, C> {
    pub fn version(&self) -> Option<Registered> {
        self.registered
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}

impl<C: RegistryClient> RegistryClient for CheckpointingRegistry<'_, C> {
    async fn register(&self, spec: &AnySpec) -> Result<Registered, RegistryError> {
        let r = self.inner.register(spec).await?;
        *self.registered.lock().unwrap_or_else(|p| p.into_inner()) = Some(r.clone());
        self.board.verifying(r.version);
        // Retried, then logged rather than fatal: the result or failure
        // report carries the version too.
        if let Err(e) = deliver(self.retry_for, "registered version", || {
            self.briefs
                .registered(self.brief_id, self.run_id, &r.id, r.version)
        })
        .await
        {
            tracing::warn!(brief = %self.brief_id, version = r.version, error = %e, "brief worker: could not tell core-api the version was registered");
        }
        Ok(r)
    }

    async fn submit_promotion(
        &self,
        id: &str,
        version: i32,
        report: &PromotionReport,
    ) -> Result<RemoteStatus, RegistryError> {
        self.inner.submit_promotion(id, version, report).await
    }

    async fn prior_rejection_reasons(&self, id: &str) -> Vec<String> {
        self.inner.prior_rejection_reasons(id).await
    }

    async fn last_version_at_ns(&self, id: &str) -> Result<Option<i64>, RegistryError> {
        self.inner.last_version_at_ns(id).await
    }

    async fn record_run(
        &self,
        run: &contracts::factory_run::FactoryRun,
    ) -> Result<(), RegistryError> {
        self.inner.record_run(run).await
    }
}

/// Everything a step needs, built once.
pub struct Worker<P: Provider, S: Sleeper, C: RegistryClient> {
    pub cfg: BriefWorkerConfig,
    pub router: BriefRouter<P, S>,
    pub prompts: PromptStore,
    pub briefs: BriefsClient,
    pub registry: C,
    pub promote_cfg: PromoteConfig,
    pub pool: sqlx::PgPool,
}

/// What one claim-and-run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stepped {
    /// Nothing queued, or the day's budget cannot hold another run.
    Idle,
    /// A result was reported: look for the next brief straight away.
    Reported,
    /// The run failed; wait a poll before claiming again, so a fast failure
    /// (a dead provider) cannot burn every attempt in a second.
    Failed,
}

impl<P: Provider, S: Sleeper, C: RegistryClient> Worker<P, S, C> {
    /// The run's figures. `aborted`: the run was dropped mid-call, so the
    /// calls in flight count at their reserved worst case: their spend never
    /// settled, and the provider may well have billed them.
    fn run_report(&self, run_id: i64, aborted: bool) -> RunReport {
        let ledger = self.router.provider().snapshot();
        let (turns, models) = self.router.provider().inner().snapshot();
        let in_flight = if aborted {
            ledger.reserved
        } else {
            Decimal::ZERO
        };
        RunReport {
            run_id,
            cost_usd: ledger.spent + in_flight,
            tokens_in: i64::try_from(ledger.input_tokens).ok(),
            tokens_out: i64::try_from(ledger.output_tokens).ok(),
            models: (!models.is_empty()).then(|| json!(models)),
            transcript: (!turns.is_empty()).then(|| json!(turns)),
            fingerprint: self.router.provider().fingerprint(),
        }
    }

    async fn send<T, F, Fut>(&self, what: &str, f: F) -> Result<T, ClientError>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<T, ClientError>>,
    {
        deliver(self.cfg.report_retry_for, what, f).await
    }

    /// A failure before anything was registered or spent.
    async fn fail(
        &self,
        board: &BriefWorkerBoard,
        c: &Claimed,
        failure: &Failure,
    ) -> anyhow::Result<Stepped> {
        self.fail_after(board, c, failure, None, false).await
    }

    /// A failure report carrying the version the run registered, if any, and
    /// whether the run was dropped mid-call.
    async fn fail_after(
        &self,
        board: &BriefWorkerBoard,
        c: &Claimed,
        failure: &Failure,
        registered: Option<Registered>,
        aborted: bool,
    ) -> anyhow::Result<Stepped> {
        let run = self.run_report(c.run_id, aborted);
        tracing::warn!(brief = %c.brief.id, run_id = c.run_id, class = failure.class, cost_usd = %run.cost_usd, reason = %failure.reason, "brief worker: run failed");
        metrics::counter!("brief_runs_failed_total", "class" => failure.class).increment(1);
        let sent = self
            .send("failure", || {
                self.briefs
                    .fail(&c.brief.id, &run, failure, registered.as_ref())
            })
            .await;
        board.finished(common::time::now_unix_ns(), Some(failure.class));
        match sent {
            Ok(()) => Ok(Stepped::Failed),
            // core-api has moved on (another run holds the brief, or it is
            // closed): this run's report is not wanted.
            Err(ClientError::Status { status, body }) if status < 500 => {
                tracing::warn!(brief = %c.brief.id, status, %body, "brief worker: core-api refused the failure report");
                Ok(Stepped::Failed)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// One claim-and-run. An `Err` (core-api unreachable on claim or on the
    /// final report) is recorded by the caller.
    pub async fn step(&self, board: &BriefWorkerBoard) -> anyhow::Result<Stepped> {
        let c = match self.briefs.claim(self.cfg.run_cap_usd).await? {
            ClaimOutcome::Nothing => {
                board.claimed_nothing(common::time::now_unix_ns());
                return Ok(Stepped::Idle);
            }
            ClaimOutcome::BudgetExhausted => {
                board.claimed_budget_exhausted(common::time::now_unix_ns());
                return Ok(Stepped::Idle);
            }
            ClaimOutcome::Work {
                claimed,
                remaining_usd,
            } => {
                board.authoring(
                    common::time::now_unix_ns(),
                    claimed.run_id,
                    &claimed.brief.id,
                    &claimed.brief.instrument_id,
                    &claimed.brief.strategy_id,
                );
                tracing::info!(brief = %claimed.brief.id, instrument = %claimed.brief.instrument_id, strategy_id = %claimed.brief.strategy_id, run_id = claimed.run_id, %remaining_usd, "brief worker: claimed");
                *claimed
            }
        };
        self.router.provider().reset();
        self.router.provider().inner().reset();
        let b = &c.brief;

        // core-api fixed the lineage; the pipeline must name the same one, or
        // the version would land outside the brief.
        let lineage = promotion::lineage::lineage_id(
            &b.instrument_id,
            &b.objective,
            Some(b.strategy_id.as_str()),
        );
        if lineage != b.strategy_id {
            let failure = Failure {
                reason: format!(
                    "the pipeline would register `{lineage}`, not the brief's `{}`",
                    b.strategy_id
                ),
                class: run_error::OTHER,
                retryable: false,
                budget: false,
            };
            return self.fail(board, &c, &failure).await;
        }

        // The gate's own window, checked before a single model call: a brief
        // the gate cannot judge must not spend anything.
        let now_ns = common::time::now_unix_ns();
        let bars = match fetch_gate_window(
            &self.pool,
            &b.instrument_id,
            &self.cfg.span,
            self.cfg.source,
            self.cfg.lookback,
            now_ns,
        )
        .await
        {
            Ok(bars) => bars,
            Err(e) => {
                let failure = Failure {
                    reason: e.to_string(),
                    class: run_error::BARS_UNAVAILABLE,
                    retryable: true,
                    budget: false,
                };
                return self.fail(board, &c, &failure).await;
            }
        };
        if bars.len() < self.cfg.min_bars {
            let failure = Failure {
                reason: format!(
                    "{} bars of {} are stored in the gate's window; it needs {}",
                    bars.len(),
                    b.instrument_id,
                    self.cfg.min_bars
                ),
                class: run_error::INSUFFICIENT_HISTORY,
                retryable: false,
                budget: false,
            };
            return self.fail(board, &c, &failure).await;
        }

        let brief = StrategyBrief {
            instrument_id: b.instrument_id.clone(),
            objective: b.objective.clone(),
            strategy_id: Some(b.strategy_id.clone()),
            context: vec![],
            long_only: b.long_only,
        };
        let checkpoint = CheckpointingRegistry {
            inner: &self.registry,
            briefs: &self.briefs,
            brief_id: &b.id,
            run_id: c.run_id,
            board,
            retry_for: self.cfg.report_retry_for,
            registered: Mutex::new(None),
        };

        // The lease is kept by its own task, so a long backtest inside the
        // run cannot starve it; if core-api says this run no longer holds the
        // brief, the run stops spending.
        let (lost_tx, lost_rx) = tokio::sync::oneshot::channel::<()>();
        let heartbeat = {
            let client = self.briefs.clone();
            let (id, run_id, every) = (b.id.clone(), c.run_id, self.cfg.heartbeat);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(every).await;
                    match client.heartbeat(&id, run_id).await {
                        Ok(true) => {}
                        Ok(false) => {
                            let _ = lost_tx.send(());
                            return;
                        }
                        Err(e) => {
                            tracing::warn!(brief = %id, error = %e, "brief worker: heartbeat not delivered")
                        }
                    }
                }
            })
        };
        let outcome = tokio::select! {
            r = run_one_brief(&self.router, &self.prompts, &brief, &bars, &self.promote_cfg, &checkpoint) => Some(r),
            _ = lost_rx => None,
        };
        heartbeat.abort();

        let registered = checkpoint.version();
        let outcome = match outcome {
            None => {
                let failure = Failure {
                    reason: "core-api reports this run no longer holds the brief".into(),
                    class: run_error::LEASE_LAPSED,
                    retryable: true,
                    budget: false,
                };
                return self.fail_after(board, &c, &failure, registered, true).await;
            }
            Some(Err(e)) => {
                return self
                    .fail_after(board, &c, &classify(&e), registered, false)
                    .await
            }
            Some(Ok(o)) => o,
        };
        let Some((strategy_id, version, status)) = outcome.submitted else {
            let failure = Failure {
                reason: "the run registered nothing: registry submission is disarmed".into(),
                class: run_error::MISCONFIGURED,
                retryable: false,
                budget: false,
            };
            return self.fail(board, &c, &failure).await;
        };
        let run = self.run_report(c.run_id, false);
        let local = match outcome.verdict {
            promotion::check::Verdict::Pass => "pass",
            promotion::check::Verdict::Fail => "fail",
        };
        let sent = self
            .send("result", || {
                self.briefs
                    .result(&b.id, &run, &strategy_id, version, Some(local))
            })
            .await;
        match sent {
            Ok(resp) => {
                tracing::info!(brief = %b.id, %strategy_id, version, registry_status = ?status, cost_usd = %run.cost_usd, core_status = %resp["brief"]["status"], "brief worker: result reported");
                metrics::counter!("brief_runs_reported_total").increment(1);
                board.finished(common::time::now_unix_ns(), None);
                Ok(Stepped::Reported)
            }
            // core-api refused the version as this brief's (another lineage
            // or instrument): the run failed, and says why.
            Err(ClientError::Status { status: 422, body }) => {
                let failure = Failure {
                    reason: format!("core-api refused v{version} of {strategy_id}: {body}"),
                    class: run_error::REGISTRY_REFUSED,
                    retryable: false,
                    budget: false,
                };
                let registered = Registered {
                    id: strategy_id.clone(),
                    version,
                };
                self.fail_after(board, &c, &failure, Some(registered), false)
                    .await
            }
            Err(ClientError::Status { status, body }) if status < 500 => {
                tracing::warn!(brief = %b.id, status, %body, "brief worker: core-api refused the result report");
                board.finished(common::time::now_unix_ns(), None);
                Ok(Stepped::Reported)
            }
            Err(e) => Err(e.into()),
        }
    }
}

/// The worker task. Holds an [`ExitGuard`], so however it ends the board
/// reads it stopped while the pod stays ready.
pub async fn run(
    cfg: BriefWorkerConfig,
    prompts: PromptStore,
    board: Arc<BriefWorkerBoard>,
) -> anyhow::Result<()> {
    let mut guard = ExitGuard::new(board.clone());
    let result = run_inner(cfg, prompts, &board).await;
    if result.is_err() {
        guard.failed();
    }
    result
}

async fn run_inner(
    cfg: BriefWorkerConfig,
    prompts: PromptStore,
    board: &BriefWorkerBoard,
) -> anyhow::Result<()> {
    let promote_cfg = PromoteConfig::from_env()
        .inspect_err(|_| board.stop_reason(stop_reason::CLIENT_INVALID))?;
    if !promote_cfg.submit_enabled {
        // A run would spend money and register nothing.
        board.stop_reason(stop_reason::REGISTRY_SUBMIT_DISARMED);
        anyhow::bail!("BRIEF_WORKER_ENABLED=true requires AGENT_SUBMIT_ENABLED=true");
    }
    if let Some(missing) = PROMPTS.iter().find(|r| prompts.get(r).is_none()) {
        board.stop_reason(stop_reason::PROMPTS_MISSING);
        anyhow::bail!("brief worker: prompt {missing}.md is missing");
    }
    let (router, facts) = build_router(&cfg)
        .inspect_err(|_| board.stop_reason(stop_reason::PROVIDER_MISCONFIGURED))?;
    board.armed(&facts);
    let briefs = BriefsClient::new(&cfg.core_api_url, &cfg.service_token, CLIENT_TIMEOUT)
        .inspect_err(|_| board.stop_reason(stop_reason::CLIENT_INVALID))?;
    let registry = HttpRegistryClient::new(
        promote_cfg.core_api_url.clone(),
        promote_cfg.bot_service_token.clone().unwrap_or_default(),
    );
    // Lazy: a market-data database that is down fails a run as
    // `bars_unavailable` (before any spend), never the worker.
    let pg = marketdata_store::PgConfig::from_env();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect_lazy_with(marketdata_store::build_options(&pg));
    let worker = Worker {
        cfg,
        router,
        prompts,
        briefs,
        registry,
        promote_cfg,
        pool,
    };
    loop {
        match worker.step(board).await {
            Ok(Stepped::Reported) => continue,
            Ok(Stepped::Idle | Stepped::Failed) => {}
            Err(e) => {
                board.retrying(common::time::now_unix_ns());
                tracing::error!(error = %e, "brief worker: step failed; retrying next poll")
            }
        }
        tokio::time::sleep(worker.cfg.poll).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::promote::client::FakeRegistryClient;
    use contracts::brief_ops::{worker_state, BriefWorkerReport};
    use llm::{MockProvider, NoopSleeper};
    use serde_json::Value;

    type Posted = Arc<Mutex<Vec<(String, Value)>>>;

    /// A core-api whose claim answers `status`/`body` and which records every
    /// other POST's path and JSON body.
    async fn stub_core_api(status: u16, body: &'static str) -> (String, Posted) {
        use axum::extract::{Path, State};
        let posted: Posted = Arc::default();
        let record = |State(p): State<Posted>,
                      Path((id, what)): Path<(String, String)>,
                      axum::Json(v): axum::Json<Value>| async move {
            p.lock().unwrap().push((format!("{id}/{what}"), v));
            axum::Json(json!({"brief": {"status": "failed"}}))
        };
        let app = axum::Router::new()
            .route(
                "/briefs/claim",
                axum::routing::post(move || async move {
                    (axum::http::StatusCode::from_u16(status).unwrap(), body)
                }),
            )
            .route("/briefs/{id}/{what}", axum::routing::post(record))
            .with_state(posted.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), posted)
    }

    fn cfg(url: &str) -> BriefWorkerConfig {
        BriefWorkerConfig {
            core_api_url: url.into(),
            service_token: "t".into(),
            poll: Duration::from_secs(15),
            heartbeat: Duration::from_secs(60),
            run_cap_usd: Decimal::TWO,
            stale_after: Duration::from_secs(60),
            span: "1m".into(),
            source: None,
            lookback: Duration::from_secs(30 * 86_400),
            min_bars: 500,
            report_retry_for: Duration::from_secs(1),
        }
    }

    fn worker(url: &str) -> Worker<MockProvider, NoopSleeper, FakeRegistryClient> {
        let router_cfg = RouterConfig::from_env_scoped("BRIEF_WORKER_TEST_UNSET_");
        let mut budget = BudgetConfig::from_router(&router_cfg, Decimal::TWO);
        budget.allow_zero_prices = true;
        // Nothing listens on port 9: a bars fetch fails fast.
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(Duration::from_secs(2))
            .connect_lazy("postgres://u:p@127.0.0.1:9/marketdata")
            .unwrap();
        Worker {
            cfg: cfg(url),
            router: Router::new(
                BudgetedProvider::new(RunRecorder::new(MockProvider::default()), budget).unwrap(),
                router_cfg,
                NoopSleeper,
            ),
            prompts: PromptStore::load(concat!(env!("CARGO_MANIFEST_DIR"), "/prompts")),
            briefs: BriefsClient::new(url, "t", CLIENT_TIMEOUT).unwrap(),
            registry: FakeRegistryClient::new(
                Registered {
                    id: "unused".into(),
                    version: 1,
                },
                RemoteStatus::Approved,
            ),
            promote_cfg: PromoteConfig::resolve(
                true,
                Some("t".into()),
                Some(url.into()),
                None,
                None,
                None,
                None,
            )
            .unwrap(),
            pool,
        }
    }

    async fn step_against(
        status: u16,
        body: &'static str,
    ) -> (
        anyhow::Result<Stepped>,
        BriefWorkerReport,
        Vec<(String, Value)>,
        usize,
    ) {
        let (url, posted) = stub_core_api(status, body).await;
        let w = worker(&url);
        let board = BriefWorkerBoard::starting(0, 15, 60, &Decimal::TWO);
        let res = w.step(&board).await;
        if res.is_err() {
            board.retrying(common::time::now_unix_ns());
        }
        let calls =
            w.router.provider().snapshot().calls as usize + w.registry.calls.lock().unwrap().len();
        let posted = posted.lock().unwrap().clone();
        (
            res,
            board.snapshot(common::time::now_unix_ns()),
            posted,
            calls,
        )
    }

    const CLAIMED: &str = r#"{"claimed":{"run_id":7,"brief":{"id":"brief_0123456789abcdef0123456789abcdef","instrument_id":"MSFT.US","objective":"Buy pullbacks in an uptrend","long_only":true,"strategy_id":"msft-us-1a2b"}},"remaining_usd":"4"}"#;
    const CLAIMED_BAD_LINEAGE: &str = r#"{"claimed":{"run_id":7,"brief":{"id":"brief_0123456789abcdef0123456789abcdef","instrument_id":"MSFT.US","objective":"Buy pullbacks in an uptrend","long_only":true,"strategy_id":"Not A Slug"}},"remaining_usd":"4"}"#;

    #[tokio::test]
    async fn nothing_queued_is_idle_and_a_spent_day_is_paused() {
        let (res, r, posted, _) = step_against(204, "").await;
        assert_eq!(res.unwrap(), Stepped::Idle);
        assert_eq!(r.state, worker_state::IDLE);
        assert!(posted.is_empty());
        let (res, r, _, _) = step_against(409, r#"{"error":"budget_exhausted"}"#).await;
        assert_eq!(res.unwrap(), Stepped::Idle);
        assert_eq!(r.state, worker_state::PAUSED_BUDGET);
        let (res, r, _, _) = step_against(500, "boom").await;
        assert!(res.is_err());
        assert_eq!(r.state, worker_state::RETRYING);
    }

    /// A brief the gate cannot judge spends nothing: the bars are checked
    /// before any model or registry call.
    #[tokio::test]
    async fn no_bars_fails_the_run_before_any_spend() {
        let (res, r, posted, calls) = step_against(200, CLAIMED).await;
        assert_eq!(res.unwrap(), Stepped::Failed);
        assert_eq!(calls, 0, "no model call and no registry call");
        assert_eq!(posted.len(), 1, "{posted:?}");
        let (path, body) = &posted[0];
        assert!(path.ends_with("/fail"), "{path}");
        assert_eq!(body["error_class"], run_error::BARS_UNAVAILABLE);
        assert_eq!(body["retryable"], true);
        assert_eq!(body["run"]["cost_usd"], "0");
        assert_eq!(body["run"]["run_id"], 7);
        assert!(body["run"]["transcript"].is_null());
        assert_eq!((r.runs_reported, r.runs_failed), (1, 1));
        assert_eq!(
            r.last_error_class.as_deref(),
            Some(run_error::BARS_UNAVAILABLE)
        );
    }

    #[tokio::test]
    async fn a_lineage_the_pipeline_would_not_name_fails_without_spending() {
        let (res, _, posted, calls) = step_against(200, CLAIMED_BAD_LINEAGE).await;
        assert_eq!(res.unwrap(), Stepped::Failed);
        assert_eq!(calls, 0);
        assert_eq!(posted[0].1["error_class"], run_error::OTHER);
        assert_eq!(posted[0].1["retryable"], false);
    }

    #[test]
    fn errors_classify_and_only_some_retry() {
        let llm = |e| FactoryError::Pipeline(PipelineError::Llm(e));
        let reg = |e| FactoryError::Promote(PromoteError::Registry(e));
        let cases: Vec<(FactoryError, &str, bool)> = vec![
            (llm(LlmError::Throttled), run_error::THROTTLED, true),
            (
                llm(LlmError::Status(529, "x".into())),
                run_error::PROVIDER_STATUS,
                true,
            ),
            (
                llm(LlmError::TokensExhausted { max_tokens: 8 }),
                run_error::TOKENS_EXHAUSTED,
                true,
            ),
            (
                llm(LlmError::Refused { category: None }),
                run_error::REFUSED,
                false,
            ),
            (
                llm(LlmError::Misconfig("k".into())),
                run_error::MISCONFIGURED,
                false,
            ),
            (
                llm(LlmError::BudgetExceeded {
                    spent: Decimal::ONE,
                    worst_case: Decimal::ONE,
                    cap: Decimal::TWO,
                }),
                run_error::RUN_CAP,
                false,
            ),
            (
                FactoryError::Pipeline(PipelineError::MissingPrompt("architect".into())),
                run_error::MISSING_PROMPT,
                false,
            ),
            (
                FactoryError::Pipeline(PipelineError::LenientParse("x".into())),
                run_error::PARSE,
                true,
            ),
            (
                FactoryError::Promote(PromoteError::Backtest("x".into())),
                run_error::BACKTEST,
                false,
            ),
            (
                reg(RegistryError::Status(422, "x".into())),
                run_error::REGISTRY_REFUSED,
                false,
            ),
            (
                reg(RegistryError::Status(503, "x".into())),
                run_error::REGISTRY_UNREACHABLE,
                true,
            ),
            (
                reg(RegistryError::Parse("x".into())),
                run_error::REGISTRY_UNREACHABLE,
                true,
            ),
            (
                FactoryError::Bars("down".into()),
                run_error::BARS_UNAVAILABLE,
                true,
            ),
        ];
        for (e, class, retryable) in cases {
            let f = classify(&e);
            assert_eq!((f.class, f.retryable), (class, retryable), "{e}");
            assert!(run_error::ALL.contains(&f.class));
            assert_eq!(f.budget, class == run_error::RUN_CAP);
        }
    }
}
