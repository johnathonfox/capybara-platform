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
use crate::prompts::PromptStore;

#[derive(Debug, Clone)]
pub struct WorkerConfig {
    pub core_api_url: String,
    pub service_token: String,
    pub poll: Duration,
    pub run_cap_usd: Decimal,
    pub news_max_chars: usize,
}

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
        Ok(Some(Self {
            core_api_url: common::config::env_or("CORE_API_URL", "http://core-api:8080"),
            service_token: token,
            poll: Duration::from_secs(common::config::env_parse("IDEA_WORKER_POLL_SECS", 30)),
            run_cap_usd,
            news_max_chars: common::config::env_parse("IDEA_NEWS_MAX_CHARS", 4000),
        }))
    }
}

pub type IdeaRouter<P, S> = Router<BudgetedProvider<P>, S>;

/// Env prefix for the worker's own LLM settings. `IDEA_LLM_PROVIDER`,
/// `IDEA_LLM_LIVE_ENABLED` and `IDEA_LLM_PRICE_*` override the shared `LLM_*`
/// keys for the committee only, so arming it on a live provider does not also
/// move the strategy factory (same process, same `LLM_*`) off mock. Unset,
/// the worker uses the shared keys exactly as before.
pub const LLM_SCOPE: &str = "IDEA_";

/// The worker's own router: the env-selected provider behind a per-run cap.
/// Zero prices are allowed only for the mock provider, which spends nothing.
pub fn build_router(cfg: &WorkerConfig) -> anyhow::Result<IdeaRouter<AnyProvider, TokioSleeper>> {
    let provider = llm::provider_from_env_scoped(LLM_SCOPE)?;
    let mock = provider.mode_label() == "mock";
    let router_cfg = RouterConfig::from_env_scoped(LLM_SCOPE);
    let mut budget = BudgetConfig::from_router(&router_cfg, cfg.run_cap_usd);
    budget.allow_zero_prices = mock;
    tracing::info!(mode = provider.mode_label(), cap_usd = %cfg.run_cap_usd, "idea worker: llm provider resolved");
    Ok(Router::new(
        BudgetedProvider::new(provider, budget)?,
        router_cfg,
        TokioSleeper,
    ))
}

/// The local gate run, sent as `runner_gate` for comparison only: core-api
/// re-runs the gate and stores its own verdict.
fn runner_gate(idea: &Value, c: &Claimed) -> Option<Value> {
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

/// One claim-and-run.
pub async fn step<P: Provider, S: Sleeper>(
    router: &IdeaRouter<P, S>,
    prompts: &PromptStore,
    client: &IdeasClient,
    macro_cache: &mut MacroCache,
    cfg: &WorkerConfig,
) -> anyhow::Result<Stepped> {
    let claimed = match client.claim().await? {
        ClaimOutcome::Nothing => return Ok(Stepped::Idle),
        ClaimOutcome::BudgetExhausted => {
            tracing::info!(
                "idea worker: daily budget exhausted; idle until core-api's day rolls over"
            );
            return Ok(Stepped::Idle);
        }
        ClaimOutcome::Work {
            claimed,
            remaining_usd,
        } => {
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
            Ok(Stepped::Reported)
        }
        Err(e) => {
            let run = report(router, &claimed, None);
            tracing::warn!(id = %claimed.idea.id, error = %e, cost_usd = %run.cost_usd, "idea worker: committee failed");
            client
                .fail(&claimed.idea.id, Some(&run), &e.to_string(), e.retryable())
                .await?;
            Ok(Stepped::Failed)
        }
    }
}

pub async fn run(cfg: WorkerConfig, prompts: PromptStore) -> anyhow::Result<()> {
    let router = build_router(&cfg)?;
    let client = IdeasClient::new(
        &cfg.core_api_url,
        &cfg.service_token,
        Duration::from_secs(30),
    )?;
    let mut macro_cache = MacroCache::default();
    loop {
        match step(&router, &prompts, &client, &mut macro_cache, &cfg).await {
            Ok(Stepped::Reported) => continue,
            Ok(Stepped::Idle | Stepped::Failed) => {}
            Err(e) => tracing::error!(error = %e, "idea worker: step failed; retrying next poll"),
        }
        tokio::time::sleep(cfg.poll).await;
    }
}
