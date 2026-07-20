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
    use llm::{MockProvider, NoopSleeper, RouterConfig, TierPrice};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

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
}
