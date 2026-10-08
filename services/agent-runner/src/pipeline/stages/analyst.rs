//! The analyst stage (Cheap tier, ADR-14): one call producing a lenient
//! `AnalystFinding` from the brief's trusted objective plus any already
//! -neutralized context paraphrases (never raw untrusted text).

use rust_decimal::Decimal;
use serde::Deserialize;

use llm::{CompletionRequest, Message, Provider, Role, Router, Sleeper, Tier};

use crate::lenient;
use crate::pipeline::error::PipelineError;
use crate::pipeline::roles;
use crate::prompts::PromptStore;

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AnalystFinding {
    pub thesis: String,
    pub key_levels: Vec<String>,
    /// Advisory only — never a gate input (the deterministic gate recomputes
    /// from spec geometry, never trusts a model's confidence score).
    pub confidence: f64,
}

pub async fn run_analyst<P: Provider, S: Sleeper>(
    router: &Router<P, S>,
    prompts: &PromptStore,
    objective: &str,
    neutralized_context: &[String],
) -> Result<AnalystFinding, PipelineError> {
    let system = prompts
        .get(roles::ANALYST)
        .ok_or_else(|| PipelineError::MissingPrompt(roles::ANALYST.to_string()))?;

    let mut user_content = format!("Objective: {objective}\n");
    if !neutralized_context.is_empty() {
        user_content.push_str("Context (neutralized):\n");
        for snippet in neutralized_context {
            user_content.push_str("- ");
            user_content.push_str(snippet);
            user_content.push('\n');
        }
    }

    let request = CompletionRequest {
        tier: Tier::Cheap,
        system,
        messages: vec![Message {
            role: Role::User,
            content: user_content,
        }],
        max_tokens: 512,
        temperature: Decimal::ZERO,
        label: roles::ANALYST.to_string(),
    };

    let response = router.complete(request).await?;
    lenient::parse_lenient::<AnalystFinding>(&response.text)
        .map_err(|e| PipelineError::LenientParse(e.to_string()))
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
            "agent-runner-analyst-test-{}-{n}",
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

    #[tokio::test]
    async fn run_analyst_parses_a_lenient_finding_with_unknown_keys_tolerated() {
        let dir = temp_prompts_dir(&[("analyst", "You are a markets analyst.")]);
        let prompts = PromptStore::load(&dir);
        let provider = MockProvider::default().with_fixture(
            roles::ANALYST,
            Tier::Cheap,
            r#"{"thesis": "oversold bounce", "key_levels": ["61500", "63000"], "confidence": 0.7, "unused_future_field": true}"#,
        );
        let router = Router::new(provider, test_router_config(), NoopSleeper);

        let finding = run_analyst(&router, &prompts, "mean reversion on BTC", &[])
            .await
            .unwrap();

        assert_eq!(finding.thesis, "oversold bounce");
        assert_eq!(finding.key_levels, vec!["61500", "63000"]);
        assert_eq!(finding.confidence, 0.7);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn run_analyst_errors_with_missing_prompt_when_analyst_md_is_absent() {
        let dir = temp_prompts_dir(&[]);
        let prompts = PromptStore::load(&dir);
        let provider = MockProvider::default();
        let router = Router::new(provider, test_router_config(), NoopSleeper);

        let err = run_analyst(&router, &prompts, "objective", &[])
            .await
            .unwrap_err();

        assert!(matches!(err, PipelineError::MissingPrompt(role) if role == "analyst"));
        std::fs::remove_dir_all(&dir).ok();
    }

    // NOTE: Router<P, S>'s `provider` field is private, so (mirroring
    // guardrail.rs's own test module) this fake holds a shared
    // Arc<Mutex<..>> handle that the test clones *before* moving the
    // provider into Router::new.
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
    async fn run_analyst_splices_every_neutralized_context_snippet_into_the_user_prompt() {
        let dir = temp_prompts_dir(&[("analyst", "You are a markets analyst.")]);
        let prompts = PromptStore::load(&dir);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let provider = CapturingProvider {
            seen: seen.clone(),
            reply_text: r#"{"thesis": "t", "key_levels": [], "confidence": 0.5}"#.to_string(),
        };
        let router = Router::new(provider, test_router_config(), NoopSleeper);
        let neutralized_context = vec![
            "paraphrased alpha signal".to_string(),
            "paraphrased macro note".to_string(),
        ];

        run_analyst(&router, &prompts, "objective", &neutralized_context)
            .await
            .unwrap();

        let captured = seen.lock().unwrap();
        assert_eq!(captured.len(), 1);
        let sent_content = &captured[0].messages[0].content;
        for snippet in &neutralized_context {
            assert!(
                sent_content.contains(snippet.as_str()),
                "expected user prompt to contain neutralized snippet {snippet:?}, got: {sent_content}"
            );
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}
