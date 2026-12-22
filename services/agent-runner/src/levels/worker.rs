//! The levels worker (DECISIONS 24): claim an operator's "Ask the analyst"
//! from core-api, make the one model call, report the proposal (or the
//! failure) with what it cost. Off unless `LEVELS_WORKER_ENABLED=true`.
//!
//! Spend is capped twice: per ask by `BudgetedProvider` (`LEVELS_RUN_CAP_USD`,
//! default $0.25), and per day by core-api, which refuses a claim once the
//! day's spend and every claim in flight would pass its cap. The operator is
//! waiting at the ticket, so it polls often (`LEVELS_WORKER_POLL_MS`, 2 s): a
//! poll is one in-cluster request that finds nothing.

use std::time::Duration;

use contracts::levels_ask::AnalystRun;
use rust_decimal::Decimal;

use llm::{
    AnyProvider, BudgetConfig, BudgetedProvider, Provider, Router, RouterConfig, Sleeper,
    TokioSleeper,
};

use super::analyst;
use super::client::{ClaimOutcome, LevelsClient};
use crate::prompts::PromptStore;

#[derive(Debug, Clone)]
pub struct LevelsWorkerConfig {
    pub core_api_url: String,
    pub service_token: String,
    pub poll: Duration,
    pub run_cap_usd: Decimal,
}

/// The core-api client's per-request bound.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(30);

impl LevelsWorkerConfig {
    /// `Ok(None)` when the worker is off (the base default).
    pub fn from_env() -> anyhow::Result<Option<Self>> {
        if !common::config::env_parse("LEVELS_WORKER_ENABLED", false) {
            return Ok(None);
        }
        let token = std::env::var("BOT_SERVICE_TOKEN")
            .ok()
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!("LEVELS_WORKER_ENABLED=true requires BOT_SERVICE_TOKEN")
            })?;
        let cap_raw = common::config::env_or("LEVELS_RUN_CAP_USD", "0.25");
        let run_cap_usd: Decimal = cap_raw
            .trim()
            .parse()
            .ok()
            .filter(|c: &Decimal| *c > Decimal::ZERO)
            .ok_or_else(|| {
                anyhow::anyhow!("LEVELS_RUN_CAP_USD={cap_raw:?} is not a positive decimal")
            })?;
        Ok(Some(Self {
            core_api_url: common::config::env_or("CORE_API_URL", "http://core-api:8080"),
            service_token: token,
            poll: Duration::from_millis(common::config::env_parse(
                "LEVELS_WORKER_POLL_MS",
                2000u64,
            )),
            run_cap_usd,
        }))
    }
}

pub type LevelsRouter<P, S> = Router<BudgetedProvider<P>, S>;

/// Env prefix for the worker's own LLM settings: `LEVELS_LLM_PROVIDER`,
/// `LEVELS_LLM_LIVE_ENABLED`, `LEVELS_LLM_PRICE_*` and the provider's model
/// ids (`LEVELS_ANTHROPIC_MODEL_*`) before the shared keys, so arming the
/// analyst live moves nothing else off mock (BACKLOG `SB-3`).
pub const LLM_SCOPE: &str = "LEVELS_";

/// The worker's own router: the env-selected provider behind a per-ask cap.
/// Zero prices are allowed only for the mock provider, which spends nothing.
pub fn build_router(
    cfg: &LevelsWorkerConfig,
) -> anyhow::Result<LevelsRouter<AnyProvider, TokioSleeper>> {
    let provider = llm::provider_from_env_scoped(LLM_SCOPE)?;
    let mock = provider.mode_label() == "mock";
    let router_cfg = RouterConfig::from_env_scoped(LLM_SCOPE);
    let mut budget = BudgetConfig::from_router(&router_cfg, cfg.run_cap_usd);
    budget.allow_zero_prices = mock;
    tracing::info!(
        mode = provider.mode_label(),
        frontier = %provider.model_for_tier(llm::Tier::Frontier),
        cap_usd = %cfg.run_cap_usd,
        "levels worker: llm provider resolved"
    );
    Ok(Router::new(
        BudgetedProvider::new(provider, budget)?,
        router_cfg,
        TokioSleeper,
    ))
}

fn run_report<P: Provider, S: Sleeper>(
    router: &LevelsRouter<P, S>,
    model: Option<String>,
) -> AnalystRun {
    let ledger = router.provider().snapshot();
    AnalystRun {
        cost_usd: ledger.spent,
        tokens_in: i64::try_from(ledger.input_tokens).ok(),
        tokens_out: i64::try_from(ledger.output_tokens).ok(),
        model,
        fingerprint: router.provider().fingerprint(),
    }
}

/// What one claim-and-answer did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stepped {
    /// Nothing queued, or the day's budget is spent.
    Idle,
    /// An answer or a failure was reported: look for the next ask now.
    Reported,
}

/// One claim-and-answer. An `Err` is core-api unreachable or erroring.
pub async fn step<P: Provider, S: Sleeper>(
    router: &LevelsRouter<P, S>,
    prompts: &PromptStore,
    client: &LevelsClient,
    cfg: &LevelsWorkerConfig,
) -> anyhow::Result<Stepped> {
    let ask = match client.claim(cfg.run_cap_usd).await? {
        ClaimOutcome::Nothing => return Ok(Stepped::Idle),
        ClaimOutcome::BudgetExhausted => {
            tracing::info!("levels worker: daily budget exhausted; asks wait for core-api's day");
            return Ok(Stepped::Idle);
        }
        ClaimOutcome::Work { ask, remaining_usd } => {
            tracing::info!(id = %ask.id, instrument = %ask.context.instrument_id, side = %ask.context.side, %remaining_usd, "levels worker: claimed");
            ask
        }
    };
    router.provider().reset();
    match analyst::ask(router, prompts, &ask.context).await {
        Ok((proposal, model)) => {
            let run = run_report(router, Some(model));
            client.result(&ask.id, &run, &proposal).await?;
            tracing::info!(id = %ask.id, cost_usd = %run.cost_usd, "levels worker: answer reported");
        }
        Err(e) => {
            let run = run_report(router, None);
            tracing::warn!(id = %ask.id, error = %e, cost_usd = %run.cost_usd, "levels worker: no answer");
            client.fail(&ask.id, &run, &e.to_string()).await?;
        }
    }
    Ok(Stepped::Reported)
}

pub async fn run(cfg: LevelsWorkerConfig, prompts: PromptStore) -> anyhow::Result<()> {
    if prompts.get(analyst::ROLE).is_none() {
        anyhow::bail!("levels worker: prompt {}.md is missing", analyst::ROLE);
    }
    let router = build_router(&cfg)?;
    let client = LevelsClient::new(&cfg.core_api_url, &cfg.service_token, CLIENT_TIMEOUT)?;
    loop {
        match step(&router, &prompts, &client, &cfg).await {
            Ok(Stepped::Reported) => continue,
            Ok(Stepped::Idle) => {}
            Err(e) => tracing::error!(error = %e, "levels worker: step failed; retrying next poll"),
        }
        tokio::time::sleep(cfg.poll).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use llm::{MockProvider, NoopSleeper, Tier};
    use std::sync::{Arc, Mutex};

    /// A core-api with one queued ask: it hands it out once, then records
    /// what the worker reports.
    async fn stub_core_api(reported: Arc<Mutex<Vec<(String, serde_json::Value)>>>) -> String {
        use axum::extract::Path;
        let ctx = serde_json::to_value(super::super::analyst::tests_context()).unwrap();
        let handed = Arc::new(Mutex::new(false));
        let r1 = reported.clone();
        let r2 = reported.clone();
        let app = axum::Router::new()
            .route(
                "/levels-asks/claim",
                axum::routing::post(move || {
                    let handed = handed.clone();
                    let ctx = ctx.clone();
                    async move {
                        let mut h = handed.lock().unwrap();
                        if *h {
                            return (axum::http::StatusCode::NO_CONTENT, String::new());
                        }
                        *h = true;
                        let body = serde_json::json!({
                            "claimed": {"id": "la_0123", "context": ctx},
                            "remaining_usd": "1.75",
                        });
                        (axum::http::StatusCode::OK, body.to_string())
                    }
                }),
            )
            .route(
                "/levels-asks/{id}/result",
                axum::routing::post(
                    move |Path(id): Path<String>, axum::Json(b): axum::Json<serde_json::Value>| {
                        let r = r1.clone();
                        async move {
                            r.lock().unwrap().push((format!("result:{id}"), b));
                            axum::http::StatusCode::OK
                        }
                    },
                ),
            )
            .route(
                "/levels-asks/{id}/fail",
                axum::routing::post(
                    move |Path(id): Path<String>, axum::Json(b): axum::Json<serde_json::Value>| {
                        let r = r2.clone();
                        async move {
                            r.lock().unwrap().push((format!("fail:{id}"), b));
                            axum::http::StatusCode::OK
                        }
                    },
                ),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    async fn run_once(answer: &str) -> Vec<(String, serde_json::Value)> {
        let reported = Arc::new(Mutex::new(Vec::new()));
        let url = stub_core_api(reported.clone()).await;
        let cfg = LevelsWorkerConfig {
            core_api_url: url.clone(),
            service_token: "t".into(),
            poll: Duration::from_millis(10),
            run_cap_usd: Decimal::new(25, 2),
        };
        let router_cfg = RouterConfig::from_env_scoped("LEVELS_WORKER_TEST_UNSET_");
        let mut budget = BudgetConfig::from_router(&router_cfg, cfg.run_cap_usd);
        budget.allow_zero_prices = true;
        let provider = MockProvider::default().with_fixture(analyst::ROLE, Tier::Frontier, answer);
        let router = Router::new(
            BudgetedProvider::new(provider, budget).unwrap(),
            router_cfg,
            NoopSleeper,
        );
        let client = LevelsClient::new(&url, "t", CLIENT_TIMEOUT).unwrap();
        let prompts = PromptStore::load(concat!(env!("CARGO_MANIFEST_DIR"), "/prompts"));
        assert_eq!(
            step(&router, &prompts, &client, &cfg).await.unwrap(),
            Stepped::Reported
        );
        assert_eq!(
            step(&router, &prompts, &client, &cfg).await.unwrap(),
            Stepped::Idle,
            "one ask, answered once"
        );
        let out = reported.lock().unwrap().clone();
        out
    }

    #[tokio::test]
    async fn an_answer_is_reported_with_its_proposal_and_run() {
        let out = run_once(
            r#"{"stop": "333.95", "target": "347.8", "stated_risk_reward": "2.1", "rationale": "under Friday's low"}"#,
        )
        .await;
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, "result:la_0123");
        assert_eq!(out[0].1["proposal"]["stop"], "333.95");
        assert_eq!(out[0].1["proposal"]["rationale"], "under Friday's low");
        assert!(out[0].1["run"]["cost_usd"].is_string());
    }

    #[tokio::test]
    async fn an_unusable_answer_is_reported_as_a_failure_after_one_retry() {
        let out = run_once("I would put the stop somewhere sensible.").await;
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, "fail:la_0123");
        assert!(
            out[0].1["error"]
                .as_str()
                .unwrap()
                .contains("unusable answer"),
            "{}",
            out[0].1
        );
    }

    #[test]
    fn the_worker_is_off_unless_armed() {
        std::env::remove_var("LEVELS_WORKER_ENABLED");
        assert!(LevelsWorkerConfig::from_env().unwrap().is_none());
    }
}
