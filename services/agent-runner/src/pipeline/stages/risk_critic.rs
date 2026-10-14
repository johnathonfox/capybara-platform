//! The risk-critic stage (Frontier tier, ADR-14): reviews the architect's
//! spec + stated metrics and returns Approve or Revise{reasons}. Lenient
//! JSON, internally tagged on `verdict` so extra model-added keys at the
//! top level are tolerated (ADR-15).

use rust_decimal::Decimal;
use serde::Deserialize;

use llm::{CompletionRequest, Message, Provider, Role, Router, Sleeper, Tier};

use crate::lenient;
use crate::pipeline::error::PipelineError;
use crate::pipeline::roles;
use crate::pipeline::stages::architect::ArchitectOutput;
use crate::pipeline::stages::spec_to_json;
use crate::prompts::PromptStore;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum CritiqueVerdict {
    Approve,
    Revise { reasons: Vec<String> },
}

pub async fn run_risk_critic<P: Provider, S: Sleeper>(
    router: &Router<P, S>,
    prompts: &PromptStore,
    architect_output: &ArchitectOutput,
    label: &str,
) -> Result<CritiqueVerdict, PipelineError> {
    let system = prompts
        .get(roles::RISK_CRITIC)
        .ok_or_else(|| PipelineError::MissingPrompt(roles::RISK_CRITIC.to_string()))?;

    let spec_json = spec_to_json(&architect_output.spec)
        .map_err(|e| PipelineError::LenientParse(e.to_string()))?;
    let claims_json = serde_json::to_string(&architect_output.claims)
        .map_err(|e| PipelineError::LenientParse(e.to_string()))?;
    let user_content = format!(
        "Proposed spec:\n{spec_json}\nStated metrics:\n{claims_json}\nRespond with one JSON \
         object: {{\"verdict\": \"approve\"}} or {{\"verdict\": \"revise\", \"reasons\": [\"...\"]}}."
    );

    let request = CompletionRequest {
        tier: Tier::Frontier,
        system,
        messages: vec![Message {
            role: Role::User,
            content: user_content,
        }],
        max_tokens: 512,
        temperature: Decimal::ZERO,
        label: label.to_string(),
    };
    let response = router.complete(request).await?;
    lenient::parse_lenient(&response.text).map_err(|e| PipelineError::LenientParse(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::spec::{parse_any, AnySpec};
    use llm::{
        CompletionResponse, LlmError, MockProvider, ModelId, NoopSleeper, RouterConfig, TierPrice,
        Usage,
    };
    use promotion::claims::StatedMetrics;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    const SPEC_JSON: &str = r#"{
  "spec_version": "0.1",
  "id": "btc-reversion-v1",
  "universe": { "asset_class": "crypto", "symbols": ["BTC-USD.X"] },
  "data": ["bars_1m"],
  "signals": [{ "id": "dip", "type": "zscore_reversion", "lookback_bars": 120, "entry_z": 2.0 }],
  "entry": { "rule": "all_signals", "order_type": "market" },
  "exit": { "stop_loss_pct": 3, "take_profit_pct": 6 },
  "sizing": { "method": "vol_target", "annual_vol_target_pct": 15, "max_position_pct": 10 },
  "risk": { "max_positions": 2, "max_gross_exposure": 0.5, "daily_loss_kill_pct": 2, "max_drawdown_kill_pct": 8 },
  "schedule": { "evaluate": "on_bar_close", "timeframe": "1h" }
}"#;

    static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_prompts_dir(files: &[(&str, &str)]) -> PathBuf {
        let n = DIR_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "agent-runner-risk-critic-test-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        for (name, content) in files {
            std::fs::write(dir.join(format!("{name}.md")), content).unwrap();
        }
        dir
    }

    fn test_router_config() -> RouterConfig {
        RouterConfig {
            token_floor_frontier: 1024,
            token_floor_cheap: 256,
            max_retries: 3,
            retry_backoff_ms: 0,
            cot_start: "<think>".to_string(),
            cot_end: "</think>".to_string(),
            price_frontier: TierPrice {
                input_per_1k: Decimal::ZERO,
                output_per_1k: Decimal::ZERO,
            },
            price_cheap: TierPrice {
                input_per_1k: Decimal::ZERO,
                output_per_1k: Decimal::ZERO,
            },
        }
    }

    fn architect_output() -> ArchitectOutput {
        let AnySpec::V1(_) = parse_any(SPEC_JSON).unwrap() else {
            panic!("expected V1");
        };
        ArchitectOutput {
            spec: parse_any(SPEC_JSON).unwrap(),
            claims: StatedMetrics {
                risk_reward: Some(Decimal::from(2)),
                expected_return_pct: None,
                max_loss_pct: None,
            },
        }
    }

    #[tokio::test]
    async fn run_risk_critic_parses_an_approve_verdict() {
        let dir = temp_prompts_dir(&[(roles::RISK_CRITIC, "You are the risk critic.")]);
        let prompts = PromptStore::load(&dir);
        let provider = MockProvider::default().with_fixture(
            roles::RISK_CRITIC,
            Tier::Frontier,
            r#"{"verdict": "approve"}"#,
        );
        let router = Router::new(provider, test_router_config(), NoopSleeper);

        let verdict = run_risk_critic(&router, &prompts, &architect_output(), roles::RISK_CRITIC)
            .await
            .unwrap();

        assert_eq!(verdict, CritiqueVerdict::Approve);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn run_risk_critic_parses_a_revise_verdict_with_reasons() {
        let dir = temp_prompts_dir(&[(roles::RISK_CRITIC, "You are the risk critic.")]);
        let prompts = PromptStore::load(&dir);
        let provider = MockProvider::default().with_fixture(
            roles::RISK_CRITIC,
            Tier::Frontier,
            r#"{"verdict": "revise", "reasons": ["tighten the stop loss"]}"#,
        );
        let router = Router::new(provider, test_router_config(), NoopSleeper);

        let verdict = run_risk_critic(&router, &prompts, &architect_output(), roles::RISK_CRITIC)
            .await
            .unwrap();

        assert_eq!(
            verdict,
            CritiqueVerdict::Revise {
                reasons: vec!["tighten the stop loss".to_string()]
            }
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn run_risk_critic_errors_with_missing_prompt_when_risk_critic_md_is_absent() {
        let dir = temp_prompts_dir(&[]);
        let prompts = PromptStore::load(&dir);
        let provider = MockProvider::default();
        let router = Router::new(provider, test_router_config(), NoopSleeper);

        let err = run_risk_critic(&router, &prompts, &architect_output(), roles::RISK_CRITIC)
            .await
            .unwrap_err();

        assert!(matches!(err, PipelineError::MissingPrompt(role) if role == "risk_critic"));
        std::fs::remove_dir_all(&dir).ok();
    }

    // NOTE: Router<P, S>'s `provider` field is private, so (mirroring
    // analyst.rs's, debate.rs's, and architect.rs's own test modules) this
    // fake holds a shared Arc<Mutex<..>> handle that the test clones
    // *before* moving the provider into Router::new. It asserts that the
    // architect's proposed spec and stated metrics actually reach the
    // outbound CompletionRequest sent to the critic model — not just that
    // they're threaded through function arguments.
    #[derive(Clone)]
    struct CapturingProvider {
        seen: Arc<Mutex<Vec<CompletionRequest>>>,
        reply_text: String,
    }

    impl Provider for CapturingProvider {
        async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LlmError> {
            self.seen.lock().unwrap().push(req.clone());
            Ok(CompletionResponse {
                stop: llm::StopReason::Complete,
                text: self.reply_text.clone(),
                model: ModelId("test-model".to_string()),
                usage: Usage {
                    input_tokens: 1,
                    output_tokens: 1,
                },
            })
        }
    }

    #[tokio::test]
    async fn run_risk_critic_splices_the_proposed_spec_and_stated_metrics_into_the_prompt() {
        let dir = temp_prompts_dir(&[(roles::RISK_CRITIC, "You are the risk critic.")]);
        let prompts = PromptStore::load(&dir);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let provider = CapturingProvider {
            seen: seen.clone(),
            reply_text: r#"{"verdict": "approve"}"#.to_string(),
        };
        let router = Router::new(provider, test_router_config(), NoopSleeper);

        run_risk_critic(&router, &prompts, &architect_output(), roles::RISK_CRITIC)
            .await
            .unwrap();

        let captured = seen.lock().unwrap();
        assert_eq!(captured.len(), 1);
        let sent_content = &captured[0].messages[0].content;
        assert!(
            sent_content.contains("btc-reversion-v1"),
            "expected prompt to contain the proposed spec's id, got: {sent_content}"
        );
        assert!(
            sent_content.contains("BTC-USD.X"),
            "expected prompt to contain the proposed spec's symbol, got: {sent_content}"
        );
        assert!(
            sent_content.contains("risk_reward"),
            "expected prompt to contain the stated metrics, got: {sent_content}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
