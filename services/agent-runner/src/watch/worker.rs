//! The triage worker (DECISIONS 44): claim one untriaged news item from
//! core-api, paraphrase and label it, report the labels (or the failure)
//! with what it cost. Off unless `TRIAGE_WORKER_ENABLED=true`.
//!
//! Spend is capped twice: per item by `BudgetedProvider`
//! (`TRIAGE_RUN_CAP_USD`, default $0.05), and per day by core-api, which
//! refuses a claim once the day's spend and every claim in flight would pass
//! `WATCH_TRIAGE_DAILY_COST_CAP_USD`. It polls every `TRIAGE_WORKER_POLL_MS`
//! (5 s) while the queue is empty and goes straight to the next item while it
//! is not, so a burst of news is labelled in minutes.

use std::time::Duration;

use contracts::watch::{NewsTriage, TriageFailure, TriageReport, WatchNews};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{json, Value};

use llm::{
    AnyProvider, BudgetConfig, BudgetedProvider, Provider, Router, RouterConfig, Sleeper,
    TokioSleeper,
};

use super::triage;
use crate::prompts::PromptStore;

#[derive(Debug, Clone)]
pub struct TriageWorkerConfig {
    pub core_api_url: String,
    pub service_token: String,
    pub poll: Duration,
    pub run_cap_usd: Decimal,
}

const CLIENT_TIMEOUT: Duration = Duration::from_secs(30);

impl TriageWorkerConfig {
    /// `Ok(None)` when the worker is off (the base default).
    pub fn from_env() -> anyhow::Result<Option<Self>> {
        if !common::config::env_parse("TRIAGE_WORKER_ENABLED", false) {
            return Ok(None);
        }
        let token = std::env::var("BOT_SERVICE_TOKEN")
            .ok()
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!("TRIAGE_WORKER_ENABLED=true requires BOT_SERVICE_TOKEN")
            })?;
        let cap_raw = common::config::env_or("TRIAGE_RUN_CAP_USD", "0.05");
        let run_cap_usd: Decimal = cap_raw
            .trim()
            .parse()
            .ok()
            .filter(|c: &Decimal| *c > Decimal::ZERO)
            .ok_or_else(|| {
                anyhow::anyhow!("TRIAGE_RUN_CAP_USD={cap_raw:?} is not a positive decimal")
            })?;
        Ok(Some(Self {
            core_api_url: common::config::env_or("CORE_API_URL", "http://core-api:8080"),
            service_token: token,
            poll: Duration::from_millis(common::config::env_parse(
                "TRIAGE_WORKER_POLL_MS",
                5000u64,
            )),
            run_cap_usd,
        }))
    }
}

pub type TriageRouter<P, S> = Router<BudgetedProvider<P>, S>;

/// Env prefix for the worker's own LLM settings (`TRIAGE_LLM_PROVIDER`,
/// `TRIAGE_LLM_LIVE_ENABLED`, `TRIAGE_LLM_PRICE_*`, `TRIAGE_ANTHROPIC_MODEL_*`)
/// before the shared keys, so arming triage moves nothing else off mock.
pub const LLM_SCOPE: &str = "TRIAGE_";

pub fn build_router(
    cfg: &TriageWorkerConfig,
) -> anyhow::Result<TriageRouter<AnyProvider, TokioSleeper>> {
    let provider = llm::provider_from_env_scoped(LLM_SCOPE)?;
    let mock = provider.mode_label() == "mock";
    let router_cfg = RouterConfig::from_env_scoped(LLM_SCOPE);
    let mut budget = BudgetConfig::from_router(&router_cfg, cfg.run_cap_usd);
    budget.allow_zero_prices = mock;
    tracing::info!(
        mode = provider.mode_label(),
        cheap = %provider.model_for_tier(llm::Tier::Cheap),
        cap_usd = %cfg.run_cap_usd,
        "triage worker: llm provider resolved"
    );
    Ok(Router::new(
        BudgetedProvider::new(provider, budget)?,
        router_cfg,
        TokioSleeper,
    ))
}

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("core-api {status}: {body}")]
    Status { status: u16, body: String },
    #[error("core-api transport: {0}")]
    Transport(String),
}

#[derive(Debug)]
pub enum ClaimOutcome {
    Work(Box<WatchNews>),
    Nothing,
    BudgetExhausted,
}

#[derive(Debug, Deserialize)]
struct ClaimResp {
    item: WatchNews,
}

/// core-api's triage routes, as the worker sees them.
#[derive(Clone)]
pub struct TriageClient {
    base: String,
    token: String,
    http: reqwest::Client,
}

impl TriageClient {
    pub fn new(base: &str, token: &str, timeout: Duration) -> anyhow::Result<Self> {
        Ok(Self {
            base: base.trim_end_matches('/').to_string(),
            token: token.to_string(),
            http: reqwest::Client::builder().timeout(timeout).build()?,
        })
    }

    pub(super) async fn post(
        &self,
        path: &str,
        body: &Value,
    ) -> Result<(u16, String), ClientError> {
        let resp = self
            .http
            .post(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .json(body)
            .send()
            .await
            .map_err(|e| ClientError::Transport(e.without_url().to_string()))?;
        let status = resp.status().as_u16();
        let text = resp
            .text()
            .await
            .map_err(|e| ClientError::Transport(e.without_url().to_string()))?;
        Ok((status, text))
    }

    pub(super) fn ok(status: u16, text: String) -> Result<(), ClientError> {
        if (200..300).contains(&status) {
            Ok(())
        } else {
            Err(ClientError::Status {
                status,
                body: text.chars().take(300).collect(),
            })
        }
    }

    pub async fn claim(&self, run_cap_usd: Decimal) -> Result<ClaimOutcome, ClientError> {
        let (status, body) = self
            .post(
                "/watch/news/claim",
                &json!({ "run_cap_usd": run_cap_usd.to_string() }),
            )
            .await?;
        match status {
            204 => Ok(ClaimOutcome::Nothing),
            409 if body.contains("budget_exhausted") => Ok(ClaimOutcome::BudgetExhausted),
            200 => {
                let r: ClaimResp = serde_json::from_str(&body)
                    .map_err(|e| ClientError::Transport(format!("decode claim: {e}")))?;
                Ok(ClaimOutcome::Work(Box::new(r.item)))
            }
            s => Err(ClientError::Status {
                status: s,
                body: body.chars().take(300).collect(),
            }),
        }
    }

    pub async fn report(&self, id: i64, rep: &TriageReport) -> Result<(), ClientError> {
        let (s, t) = self
            .post(
                &format!("/watch/news/{id}/triage"),
                &serde_json::to_value(rep).unwrap_or(Value::Null),
            )
            .await?;
        Self::ok(s, t)
    }

    pub async fn fail(&self, id: i64, f: &TriageFailure) -> Result<(), ClientError> {
        let (s, t) = self
            .post(
                &format!("/watch/news/{id}/fail"),
                &serde_json::to_value(f).unwrap_or(Value::Null),
            )
            .await?;
        Self::ok(s, t)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stepped {
    Idle,
    Reported,
}

/// One claim-and-label. An `Err` is core-api unreachable or erroring.
pub async fn step<P: Provider, S: Sleeper>(
    router: &TriageRouter<P, S>,
    prompts: &PromptStore,
    client: &TriageClient,
    cfg: &TriageWorkerConfig,
) -> anyhow::Result<Stepped> {
    let item = match client.claim(cfg.run_cap_usd).await? {
        ClaimOutcome::Nothing => return Ok(Stepped::Idle),
        ClaimOutcome::BudgetExhausted => {
            tracing::info!("triage worker: daily budget exhausted; news waits for core-api's day");
            return Ok(Stepped::Idle);
        }
        ClaimOutcome::Work(item) => item,
    };
    router.provider().reset();
    let outcome = triage::triage(router, prompts, &item).await;
    let spent = router.provider().snapshot().spent;
    let fingerprint = router.provider().fingerprint();
    match outcome {
        Ok((t, model)) => {
            let NewsTriage {
                ref sentiment,
                ref impact,
                ..
            } = t;
            tracing::info!(id = item.id, %sentiment, %impact, cost_usd = %spent, "triage worker: labelled");
            client
                .report(
                    item.id,
                    &TriageReport {
                        triage: t.clone(),
                        cost_usd: spent,
                        model: Some(model),
                        fingerprint,
                    },
                )
                .await?;
        }
        Err(e) => {
            tracing::warn!(id = item.id, kind = e.kind(), cost_usd = %spent, "triage worker: no label");
            client
                .fail(
                    item.id,
                    &TriageFailure {
                        cost_usd: spent,
                        error: e.kind().to_string(),
                        fingerprint,
                    },
                )
                .await?;
        }
    }
    Ok(Stepped::Reported)
}

/// The prompts the worker needs that the store does not hold.
pub fn missing_prompts(prompts: &PromptStore) -> Vec<&'static str> {
    [triage::ROLE, "guardrail_paraphrase"]
        .into_iter()
        .filter(|role| prompts.get(role).is_none())
        .collect()
}

/// Waits, without claiming, while a prompt is missing: on the paper host the
/// prompt ConfigMap is synced after the rollout, so a new prompt can arrive
/// a minute after the pod that needs it (2026-11-30: the worker stopped at
/// boot on a missing `watch_triage.md` and labelled nothing all morning).
/// The store re-reads only files it saw when it loaded, so while one is
/// missing the worker rescans the directory (`AGENT_PROMPTS_DIR`) each poll,
/// and starts once they land.
pub async fn run(cfg: TriageWorkerConfig, mut prompts: PromptStore) -> anyhow::Result<()> {
    let router = build_router(&cfg)?;
    let client = TriageClient::new(&cfg.core_api_url, &cfg.service_token, CLIENT_TIMEOUT)?;
    let mut waiting = false;
    loop {
        let missing = missing_prompts(&prompts);
        if !missing.is_empty() {
            if !waiting {
                tracing::error!(
                    ?missing,
                    "triage worker: prompts missing; waiting for them, claiming nothing"
                );
                waiting = true;
            }
            tokio::time::sleep(cfg.poll).await;
            prompts = PromptStore::from_env();
            continue;
        }
        if waiting {
            tracing::info!("triage worker: prompts present; starting");
            waiting = false;
        }
        match step(&router, &prompts, &client, &cfg).await {
            Ok(Stepped::Reported) => continue,
            Ok(Stepped::Idle) => {}
            Err(e) => tracing::error!(error = %e, "triage worker: step failed; retrying next poll"),
        }
        tokio::time::sleep(cfg.poll).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use llm::{MockProvider, NoopSleeper, Tier};
    use std::sync::{Arc, Mutex};

    async fn stub_core_api(reported: Arc<Mutex<Vec<(String, Value)>>>) -> String {
        use axum::extract::Path;
        let item = serde_json::to_value(super::super::triage::test_item()).unwrap();
        let handed = Arc::new(Mutex::new(false));
        let (r1, r2) = (reported.clone(), reported.clone());
        let app = axum::Router::new()
            .route(
                "/watch/news/claim",
                axum::routing::post(move || {
                    let handed = handed.clone();
                    let item = item.clone();
                    async move {
                        let mut h = handed.lock().unwrap();
                        if *h {
                            return (axum::http::StatusCode::NO_CONTENT, String::new());
                        }
                        *h = true;
                        let body = json!({ "item": item, "remaining_usd": "9.95" });
                        (axum::http::StatusCode::OK, body.to_string())
                    }
                }),
            )
            .route(
                "/watch/news/{id}/triage",
                axum::routing::post(
                    move |Path(id): Path<i64>, axum::Json(b): axum::Json<Value>| {
                        let r = r1.clone();
                        async move {
                            r.lock().unwrap().push((format!("triage:{id}"), b));
                            axum::http::StatusCode::OK
                        }
                    },
                ),
            )
            .route(
                "/watch/news/{id}/fail",
                axum::routing::post(
                    move |Path(id): Path<i64>, axum::Json(b): axum::Json<Value>| {
                        let r = r2.clone();
                        async move {
                            r.lock().unwrap().push((format!("fail:{id}"), b));
                            axum::http::StatusCode::NO_CONTENT
                        }
                    },
                ),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    async fn run_once(answer: &str) -> Vec<(String, Value)> {
        let reported = Arc::new(Mutex::new(Vec::new()));
        let url = stub_core_api(reported.clone()).await;
        let cfg = TriageWorkerConfig {
            core_api_url: url.clone(),
            service_token: "t".into(),
            poll: Duration::from_millis(10),
            run_cap_usd: Decimal::new(5, 2),
        };
        let router_cfg = RouterConfig::from_env_scoped("TRIAGE_WORKER_TEST_UNSET_");
        let mut budget = BudgetConfig::from_router(&router_cfg, cfg.run_cap_usd);
        budget.allow_zero_prices = true;
        let provider = MockProvider::default()
            .with_fixture(
                "guardrail-neutralize:news-feed",
                Tier::Cheap,
                "The company lowered its quarterly outlook.",
            )
            .with_fixture(triage::ROLE, Tier::Cheap, answer);
        let router = Router::new(
            BudgetedProvider::new(provider, budget).unwrap(),
            router_cfg,
            NoopSleeper,
        );
        let client = TriageClient::new(&url, "t", CLIENT_TIMEOUT).unwrap();
        let prompts = PromptStore::load(concat!(env!("CARGO_MANIFEST_DIR"), "/prompts"));
        assert_eq!(
            step(&router, &prompts, &client, &cfg).await.unwrap(),
            Stepped::Reported
        );
        assert_eq!(
            step(&router, &prompts, &client, &cfg).await.unwrap(),
            Stepped::Idle
        );
        let r = reported.lock().unwrap().clone();
        r
    }

    #[test]
    fn missing_prompts_are_named_and_the_shipped_ones_are_present() {
        let dir = std::env::temp_dir().join(format!("triage-prompts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let empty = PromptStore::load(&dir);
        assert_eq!(
            missing_prompts(&empty),
            vec![triage::ROLE, "guardrail_paraphrase"]
        );
        let shipped = PromptStore::load(concat!(env!("CARGO_MANIFEST_DIR"), "/prompts"));
        assert!(missing_prompts(&shipped).is_empty());
    }

    #[tokio::test]
    async fn a_label_is_reported_with_its_cost() {
        let r = run_once(
            "{\"sentiment\": \"negative\", \"impact\": \"major\", \"note\": \"Outlook lowered.\"}",
        )
        .await;
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].0, "triage:11");
        assert_eq!(r[0].1["triage"]["sentiment"], "negative");
        assert_eq!(r[0].1["triage"]["impact"], "major");
        assert!(r[0].1["cost_usd"].is_string(), "a decimal string");
    }

    #[tokio::test]
    async fn an_unusable_answer_twice_is_a_failure_with_a_short_kind() {
        let r = run_once("I think this is bad news").await;
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].0, "fail:11");
        assert_eq!(r[0].1["error"], "unparseable");
    }
}
