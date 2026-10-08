//! The debate stage (Cheap tier, ADR-14): a single bull-vs-bear round with a
//! judge synthesis — three calls, each a lenient JSON turn, assembled into
//! one `DebateOutcome`.

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use llm::{CompletionRequest, Message, Provider, Role, Router, Sleeper, Tier};

use crate::lenient;
use crate::pipeline::error::PipelineError;
use crate::pipeline::roles;
use crate::pipeline::stages::analyst::AnalystFinding;
use crate::prompts::PromptStore;

#[derive(Debug, Clone, PartialEq, Deserialize)]
struct BullTurn {
    argument: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
struct BearTurn {
    argument: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
struct JudgeSynthesis {
    synthesis: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DebateOutcome {
    pub bull: String,
    pub bear: String,
    pub synthesis: String,
}

pub async fn run_debate<P: Provider, S: Sleeper>(
    router: &Router<P, S>,
    prompts: &PromptStore,
    objective: &str,
    analyst: &AnalystFinding,
) -> Result<DebateOutcome, PipelineError> {
    let bull_system = prompts
        .get(roles::DEBATE_BULL)
        .ok_or_else(|| PipelineError::MissingPrompt(roles::DEBATE_BULL.to_string()))?;
    let bear_system = prompts
        .get(roles::DEBATE_BEAR)
        .ok_or_else(|| PipelineError::MissingPrompt(roles::DEBATE_BEAR.to_string()))?;
    let judge_system = prompts
        .get(roles::DEBATE_JUDGE)
        .ok_or_else(|| PipelineError::MissingPrompt(roles::DEBATE_JUDGE.to_string()))?;

    let analyst_summary = format!(
        "Objective: {objective}\nAnalyst thesis: {}\nKey levels: {}",
        analyst.thesis,
        analyst.key_levels.join(", ")
    );

    let bull_request = CompletionRequest {
        tier: Tier::Cheap,
        system: bull_system,
        messages: vec![Message {
            role: Role::User,
            content: analyst_summary.clone(),
        }],
        max_tokens: 512,
        temperature: Decimal::ZERO,
        label: roles::DEBATE_BULL.to_string(),
    };
    let bull_response = router.complete(bull_request).await?;
    let bull: BullTurn = lenient::parse_lenient(&bull_response.text)
        .map_err(|e| PipelineError::LenientParse(e.to_string()))?;

    let bear_request = CompletionRequest {
        tier: Tier::Cheap,
        system: bear_system,
        messages: vec![Message {
            role: Role::User,
            content: analyst_summary,
        }],
        max_tokens: 512,
        temperature: Decimal::ZERO,
        label: roles::DEBATE_BEAR.to_string(),
    };
    let bear_response = router.complete(bear_request).await?;
    let bear: BearTurn = lenient::parse_lenient(&bear_response.text)
        .map_err(|e| PipelineError::LenientParse(e.to_string()))?;

    let judge_content = format!("Bull case: {}\nBear case: {}", bull.argument, bear.argument);
    let judge_request = CompletionRequest {
        tier: Tier::Cheap,
        system: judge_system,
        messages: vec![Message {
            role: Role::User,
            content: judge_content,
        }],
        max_tokens: 512,
        temperature: Decimal::ZERO,
        label: roles::DEBATE_JUDGE.to_string(),
    };
    let judge_response = router.complete(judge_request).await?;
    let judge: JudgeSynthesis = lenient::parse_lenient(&judge_response.text)
        .map_err(|e| PipelineError::LenientParse(e.to_string()))?;

    Ok(DebateOutcome {
        bull: bull.argument,
        bear: bear.argument,
        synthesis: judge.synthesis,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use llm::{
        CompletionResponse, LlmError, MockProvider, ModelId, NoopSleeper, RouterConfig, TierPrice,
        Usage,
    };
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_prompts_dir(files: &[(&str, &str)]) -> PathBuf {
        let n = DIR_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "agent-runner-debate-test-{}-{n}",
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

    fn full_debate_prompts_dir() -> PathBuf {
        temp_prompts_dir(&[
            (roles::DEBATE_BULL, "Argue the bull case."),
            (roles::DEBATE_BEAR, "Argue the bear case."),
            (roles::DEBATE_JUDGE, "Synthesize a verdict."),
        ])
    }

    #[tokio::test]
    async fn run_debate_assembles_bull_bear_and_judge_into_one_outcome() {
        let dir = full_debate_prompts_dir();
        let prompts = PromptStore::load(&dir);
        let provider = MockProvider::default()
            .with_fixture(
                roles::DEBATE_BULL,
                Tier::Cheap,
                r#"{"argument": "oversold, expect a bounce"}"#,
            )
            .with_fixture(
                roles::DEBATE_BEAR,
                Tier::Cheap,
                r#"{"argument": "funding still crowded short"}"#,
            )
            .with_fixture(
                roles::DEBATE_JUDGE,
                Tier::Cheap,
                r#"{"synthesis": "modest long bias, tight risk"}"#,
            );
        let router = Router::new(provider, test_router_config(), NoopSleeper);
        let finding = AnalystFinding {
            thesis: "oversold bounce".to_string(),
            key_levels: vec!["61500".to_string()],
            confidence: 0.7,
        };

        let outcome = run_debate(&router, &prompts, "mean reversion on BTC", &finding)
            .await
            .unwrap();

        assert_eq!(outcome.bull, "oversold, expect a bounce");
        assert_eq!(outcome.bear, "funding still crowded short");
        assert_eq!(outcome.synthesis, "modest long bias, tight risk");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn run_debate_errors_with_missing_prompt_when_debate_bear_md_is_absent() {
        let dir = temp_prompts_dir(&[(roles::DEBATE_BULL, "Argue the bull case.")]);
        let prompts = PromptStore::load(&dir);
        let provider = MockProvider::default();
        let router = Router::new(provider, test_router_config(), NoopSleeper);
        let finding = AnalystFinding {
            thesis: "x".to_string(),
            key_levels: vec![],
            confidence: 0.5,
        };

        let err = run_debate(&router, &prompts, "objective", &finding)
            .await
            .unwrap_err();

        assert!(matches!(err, PipelineError::MissingPrompt(role) if role == "debate_bear"));
        std::fs::remove_dir_all(&dir).ok();
    }

    // NOTE: Router<P, S>'s `provider` field is private, so (mirroring
    // analyst.rs's own test module) this fake holds a shared
    // Arc<Mutex<..>> handle that the test clones *before* moving the
    // provider into Router::new. It replies differently per request
    // label (rather than one fixed reply) so the bull and bear
    // arguments are distinguishable in the judge's captured prompt.
    #[derive(Clone)]
    struct CapturingProvider {
        seen: Arc<Mutex<Vec<CompletionRequest>>>,
    }

    impl Provider for CapturingProvider {
        async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LlmError> {
            self.seen.lock().unwrap().push(req.clone());
            let text = match req.label.as_str() {
                roles::DEBATE_BULL => r#"{"argument": "oversold, expect a bounce"}"#,
                roles::DEBATE_BEAR => r#"{"argument": "funding still crowded short"}"#,
                _ => r#"{"synthesis": "modest long bias, tight risk"}"#,
            };
            Ok(CompletionResponse {
                stop: llm::StopReason::Complete,
                text: text.to_string(),
                model: ModelId("test-model".to_string()),
                usage: Usage {
                    input_tokens: 1,
                    output_tokens: 1,
                },
            })
        }
    }

    #[tokio::test]
    async fn run_debate_feeds_both_bull_and_bear_arguments_into_the_judge_prompt() {
        let dir = full_debate_prompts_dir();
        let prompts = PromptStore::load(&dir);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let provider = CapturingProvider { seen: seen.clone() };
        let router = Router::new(provider, test_router_config(), NoopSleeper);
        let finding = AnalystFinding {
            thesis: "oversold bounce".to_string(),
            key_levels: vec!["61500".to_string()],
            confidence: 0.7,
        };

        run_debate(&router, &prompts, "mean reversion on BTC", &finding)
            .await
            .unwrap();

        let captured = seen.lock().unwrap();
        assert_eq!(captured.len(), 3);
        let judge_call = captured
            .iter()
            .find(|r| r.label == roles::DEBATE_JUDGE)
            .expect("judge call must be captured");
        let judge_content = &judge_call.messages[0].content;
        assert!(
            judge_content.contains("oversold, expect a bounce"),
            "expected judge prompt to contain the bull argument, got: {judge_content}"
        );
        assert!(
            judge_content.contains("funding still crowded short"),
            "expected judge prompt to contain the bear argument, got: {judge_content}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
