//! The idea worker: claim a ready idea from core-api, run the committee,
//! report the result (or the failure) with the run's cost. Off unless
//! `IDEA_WORKER_ENABLED=true`.
//!
//! Spend is capped twice: per run by `BudgetedProvider` (`IDEA_RUN_CAP_USD`,
//! default $2), and per day by core-api, which refuses a claim once the day's
//! recorded run costs reach its cap.

use std::time::Duration;

use rust_decimal::Decimal;
use serde_json::{json, Value};

use llm::{
    AnyProvider, BudgetConfig, BudgetedProvider, Provider, Router, RouterConfig, Sleeper,
    TokioSleeper,
};

use super::client::{ClaimOutcome, Claimed, IdeasClient, RunReport};
use super::committee::{self, MacroCache, Outcome};
use super::status::{ExitGuard, ProviderFacts, WorkerBoard};
use crate::prompts::PromptStore;

#[derive(Debug, Clone)]
pub struct WorkerConfig {
    pub core_api_url: String,
    pub service_token: String,
    pub poll: Duration,
    pub run_cap_usd: Decimal,
    pub news_max_chars: usize,
    /// How long a polling worker may go without a claim before its report
    /// reads it as stalled (`IDEA_WORKER_STALE_AFTER_SECS`).
    pub stale_after: Duration,
}

/// The core-api client's per-request bound; a stall bound below a poll plus
/// one hung request would flag a healthy loop.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(30);

impl WorkerConfig {
    /// `Ok(None)` when the worker is off (the base default).
    pub fn from_env() -> anyhow::Result<Option<Self>> {
        if !common::config::env_parse("IDEA_WORKER_ENABLED", false) {
            return Ok(None);
        }
        let token = std::env::var("BOT_SERVICE_TOKEN")
            .ok()
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!("IDEA_WORKER_ENABLED=true requires BOT_SERVICE_TOKEN")
            })?;
        let cap_raw = common::config::env_or("IDEA_RUN_CAP_USD", "2");
        let run_cap_usd: Decimal = cap_raw
            .trim()
            .parse()
            .map_err(|_| anyhow::anyhow!("IDEA_RUN_CAP_USD={cap_raw:?} is not a decimal"))?;
        let poll = Duration::from_secs(common::config::env_parse("IDEA_WORKER_POLL_SECS", 30));
        // Default: two polls plus one client timeout.
        let default_stale = 2 * poll.as_secs() + CLIENT_TIMEOUT.as_secs();
        Ok(Some(Self {
            core_api_url: common::config::env_or("CORE_API_URL", "http://core-api:8080"),
            service_token: token,
            poll,
            run_cap_usd,
            news_max_chars: common::config::env_parse("IDEA_NEWS_MAX_CHARS", 4000),
            stale_after: Duration::from_secs(common::config::env_parse(
                "IDEA_WORKER_STALE_AFTER_SECS",
                default_stale,
            )),
        }))
    }
}

pub type IdeaRouter<P, S> = Router<BudgetedProvider<P>, S>;

/// Env prefix for the worker's own LLM settings. `IDEA_LLM_PROVIDER`,
/// `IDEA_LLM_LIVE_ENABLED` and `IDEA_LLM_PRICE_*` override the shared `LLM_*`
/// keys for the committee only, so arming it on a live provider does not also
/// move the strategy factory (same process, same `LLM_*`) off mock. The
/// provider's model ids are scoped the same way (`IDEA_ANTHROPIC_MODEL_*`
/// before `ANTHROPIC_MODEL_*`, BACKLOG `SB-3`). Unset, the worker uses the
/// shared keys exactly as before.
pub const LLM_SCOPE: &str = "IDEA_";

/// The worker's own router: the env-selected provider behind a per-run cap.
/// Zero prices are allowed only for the mock provider, which spends nothing.
pub fn build_router(
    cfg: &WorkerConfig,
) -> anyhow::Result<(IdeaRouter<AnyProvider, TokioSleeper>, ProviderFacts)> {
    let provider = llm::provider_from_env_scoped(LLM_SCOPE)?;
    let facts = ProviderFacts::of(&provider);
    let mock = provider.mode_label() == "mock";
    let router_cfg = RouterConfig::from_env_scoped(LLM_SCOPE);
    let mut budget = BudgetConfig::from_router(&router_cfg, cfg.run_cap_usd);
    budget.allow_zero_prices = mock;
    tracing::info!(
        mode = provider.mode_label(),
        frontier = %provider.model_for_tier(llm::Tier::Frontier),
        cheap = %provider.model_for_tier(llm::Tier::Cheap),
        cap_usd = %cfg.run_cap_usd,
        "idea worker: llm provider resolved"
    );
    Ok((
        Router::new(
            BudgetedProvider::new(provider, budget)?,
            router_cfg,
            TokioSleeper,
        ),
        facts,
    ))
}

/// The local gate run, sent as `runner_gate` for comparison only: core-api
/// re-runs the gate and stores its own verdict. The F-44 replay judges its
/// ideas with it too: the same `trade_idea::check_idea` core-api runs, on
/// the same stored context, with core-api's default config (the devbox sets
/// none of `IDEA_MIN_RISK_REWARD` and its siblings).
pub fn runner_gate(idea: &Value, c: &Claimed) -> Option<Value> {
    let parsed: contracts::idea::TradeIdea = serde_json::from_value(idea.clone()).ok()?;
    let ctx = trade_idea::GateContext {
        expected_symbol: c.idea.symbol.clone(),
        reference_px: c.context.reference_px,
        direction_hint: c.idea.direction_hint.as_deref().and_then(|h| match h {
            "long" => Some(contracts::idea::Direction::Long),
            "short" => Some(contracts::idea::Direction::Short),
            _ => None,
        }),
        shortable: c.context.shortable,
        atr14: c.context.atr14,
        earnings_in_days: c
            .context
            .earnings_in_days
            .and_then(|d| u32::try_from(d).ok()),
        earnings_reported_days_ago: c
            .context
            .earnings_reported_days_ago
            .and_then(|d| u32::try_from(d).ok()),
        earnings_clear_days: crate::ideas::brief::earnings_clear_days(&c.context.payload),
    };
    serde_json::to_value(trade_idea::check_idea(
        &parsed,
        &ctx,
        &trade_idea::IdeaGateConfig::default(),
    ))
    .ok()
}

pub fn report<P: Provider, S: Sleeper>(
    router: &IdeaRouter<P, S>,
    c: &Claimed,
    out: Option<&Outcome>,
) -> RunReport {
    let ledger = router.provider().snapshot();
    RunReport {
        run_id: c.run_id,
        cost_usd: ledger.spent,
        tokens_in: i64::try_from(ledger.input_tokens).ok(),
        tokens_out: i64::try_from(ledger.output_tokens).ok(),
        models: out.map(|o| json!(o.models)),
        transcript: out.map(|o| json!(o.transcript)),
        fingerprint: router.provider().fingerprint(),
        runner_gate: out
            .and_then(|o| o.idea.as_ref())
            .and_then(|i| runner_gate(i, c)),
    }
}

/// What one claim-and-run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stepped {
    /// Nothing ready, or the day's budget is spent.
    Idle,
    /// A result was reported: look for the next idea straight away.
    Reported,
    /// The committee failed and the idea was handed back. Wait a poll
    /// before claiming again, or a fast failure (a dead provider) burns
    /// every attempt core-api allows in milliseconds.
    Failed,
}

/// One claim-and-run. Every outcome is recorded on `board`; an `Err` (core-api
/// unreachable or erroring) is recorded by the caller.
pub async fn step<P: Provider, S: Sleeper>(
    router: &IdeaRouter<P, S>,
    prompts: &PromptStore,
    client: &IdeasClient,
    macro_cache: &mut MacroCache,
    cfg: &WorkerConfig,
    board: &WorkerBoard,
) -> anyhow::Result<Stepped> {
    let claimed = match client.claim().await? {
        ClaimOutcome::Nothing => {
            board.claimed_nothing(common::time::now_unix_ns());
            return Ok(Stepped::Idle);
        }
        ClaimOutcome::BudgetExhausted => {
            board.claimed_budget_exhausted(common::time::now_unix_ns());
            tracing::info!(
                "idea worker: daily budget exhausted; idle until core-api's day rolls over"
            );
            return Ok(Stepped::Idle);
        }
        ClaimOutcome::Work {
            claimed,
            remaining_usd,
        } => {
            board.analyzing(
                common::time::now_unix_ns(),
                claimed.run_id,
                &claimed.idea.id,
                &claimed.idea.symbol,
            );
            tracing::info!(id = %claimed.idea.id, symbol = %claimed.idea.symbol, run_id = claimed.run_id, %remaining_usd, "idea worker: claimed");
            claimed
        }
    };
    router.provider().reset();
    match committee::run(router, prompts, &claimed, macro_cache, cfg.news_max_chars).await {
        Ok(out) => {
            let run = report(router, &claimed, Some(&out));
            let resp = client
                .result(
                    &claimed.idea.id,
                    &run,
                    out.idea.as_ref(),
                    out.rejection_reason.as_deref(),
                )
                .await?;
            tracing::info!(
                id = %claimed.idea.id,
                cost_usd = %run.cost_usd,
                produced_idea = out.idea.is_some(),
                core_status = %resp["idea"]["status"],
                "idea worker: result reported"
            );
            board.finished(common::time::now_unix_ns(), None);
            Ok(Stepped::Reported)
        }
        Err(e) => {
            let run = report(router, &claimed, None);
            tracing::warn!(id = %claimed.idea.id, error = %e, cost_usd = %run.cost_usd, "idea worker: committee failed");
            let reason = e.to_string();
            client
                .fail(&claimed.idea.id, Some(&run), &reason, e.retryable())
                .await?;
            let class = contracts::idea_ops::classify_run_error(
                Some(contracts::idea_ops::run_outcome::FAILED),
                Some(&reason),
            );
            board.finished(common::time::now_unix_ns(), class);
            Ok(Stepped::Failed)
        }
    }
}

/// The worker task. Holds an [`ExitGuard`], so however it ends (an error
/// building its router or client, a panic) the board reads it stopped while
/// the pod stays ready.
pub async fn run(
    cfg: WorkerConfig,
    prompts: PromptStore,
    board: std::sync::Arc<WorkerBoard>,
) -> anyhow::Result<()> {
    let mut guard = ExitGuard::new(board.clone());
    let result = run_inner(cfg, prompts, &board).await;
    if result.is_err() {
        guard.failed();
    }
    result
}

async fn run_inner(
    cfg: WorkerConfig,
    prompts: PromptStore,
    board: &WorkerBoard,
) -> anyhow::Result<()> {
    let (router, facts) = build_router(&cfg).inspect_err(|_| {
        board.stop_reason(contracts::idea_ops::stop_reason::PROVIDER_MISCONFIGURED)
    })?;
    board.armed(&facts);
    let client = IdeasClient::new(&cfg.core_api_url, &cfg.service_token, CLIENT_TIMEOUT)
        .inspect_err(|_| board.stop_reason(contracts::idea_ops::stop_reason::CLIENT_INVALID))?;
    let mut macro_cache = MacroCache::default();
    loop {
        match step(&router, &prompts, &client, &mut macro_cache, &cfg, board).await {
            Ok(Stepped::Reported) => continue,
            Ok(Stepped::Idle | Stepped::Failed) => {}
            Err(e) => {
                board.retrying(common::time::now_unix_ns());
                tracing::error!(error = %e, "idea worker: step failed; retrying next poll")
            }
        }
        tokio::time::sleep(cfg.poll).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::idea_ops::{claim, worker_state, IdeaWorkerReport};
    use llm::{MockProvider, NoopSleeper};

    /// A core-api whose `POST /ideas/claim` always answers `status`/`body`.
    async fn stub_core_api(status: u16, body: &'static str) -> String {
        let app = axum::Router::new().route(
            "/ideas/claim",
            axum::routing::post(move || async move {
                (axum::http::StatusCode::from_u16(status).unwrap(), body)
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    /// One `step` against the stub, recorded the way `run_inner` records it.
    async fn step_against(status: u16, body: &'static str) -> (bool, IdeaWorkerReport) {
        let url = stub_core_api(status, body).await;
        let cfg = WorkerConfig {
            core_api_url: url,
            service_token: "t".into(),
            poll: Duration::from_secs(30),
            run_cap_usd: Decimal::TWO,
            news_max_chars: 100,
            stale_after: Duration::from_secs(90),
        };
        let router_cfg = RouterConfig::from_env_scoped("IDEA_WORKER_TEST_UNSET_");
        let mut budget = BudgetConfig::from_router(&router_cfg, cfg.run_cap_usd);
        budget.allow_zero_prices = true;
        let router = Router::new(
            BudgetedProvider::new(MockProvider::default(), budget).unwrap(),
            router_cfg,
            NoopSleeper,
        );
        let client = IdeasClient::new(&cfg.core_api_url, "t", CLIENT_TIMEOUT).unwrap();
        let board = WorkerBoard::starting(0, 30, 90, &cfg.run_cap_usd);
        let prompts = PromptStore::load("services/agent-runner/prompts");
        let mut cache = MacroCache::default();
        let res = step(&router, &prompts, &client, &mut cache, &cfg, &board).await;
        let ok = res.is_ok();
        if !ok {
            board.retrying(common::time::now_unix_ns());
        }
        (ok, board.snapshot(common::time::now_unix_ns()))
    }

    #[tokio::test]
    async fn nothing_to_claim_reads_idle() {
        let (ok, r) = step_against(204, "").await;
        assert!(ok);
        assert_eq!(r.state, worker_state::IDLE);
        assert_eq!(r.last_claim.as_deref(), Some(claim::NOTHING));
    }

    #[tokio::test]
    async fn a_spent_day_reads_paused_for_budget() {
        let (ok, r) = step_against(409, r#"{"error":"budget_exhausted"}"#).await;
        assert!(ok);
        assert_eq!(r.state, worker_state::PAUSED_BUDGET);
        assert_eq!(r.last_claim.as_deref(), Some(claim::BUDGET_EXHAUSTED));
    }

    #[tokio::test]
    async fn a_core_api_error_reads_retrying_not_idle() {
        let (ok, r) = step_against(500, "boom").await;
        assert!(!ok);
        assert_eq!(r.state, worker_state::RETRYING);
        assert_eq!(r.last_claim.as_deref(), Some(claim::ERROR));
        assert_eq!(
            r.last_error_class, None,
            "a step error leaves the run's verdict"
        );
        assert!(r.last_step_error_at_ns.is_some());
    }
}
