//! The DEFAULT provider (design doc Component 2): a pure function of the
//! request — no network, no RNG, no wall clock. Returns a fixture (keyed by
//! `label`+`tier`) if one was registered, else a templated echo. This is
//! what CI and the whole agent pipeline (slice P) run against, so the
//! factory is fully testable and reproducible without spending a cent.

use std::collections::HashMap;

use crate::error::LlmError;
use crate::provider::Provider;
use crate::types::{CompletionRequest, CompletionResponse, ModelId, Tier, Usage};

#[derive(Default)]
pub struct MockProvider {
    fixtures: HashMap<(String, Tier), String>,
}

impl MockProvider {
    pub fn with_fixture(
        mut self,
        label: impl Into<String>,
        tier: Tier,
        text: impl Into<String>,
    ) -> Self {
        self.fixtures.insert((label.into(), tier), text.into());
        self
    }

    /// The model id a tier reports (`mock-frontier`, `mock-cheap`).
    pub fn model_for(tier: Tier) -> ModelId {
        match tier {
            Tier::Frontier => ModelId("mock-frontier".to_string()),
            Tier::Cheap => ModelId("mock-cheap".to_string()),
        }
    }
}

impl Provider for MockProvider {
    async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LlmError> {
        let key = (req.label.clone(), req.tier);
        let text = self.fixtures.get(&key).cloned().unwrap_or_else(|| {
            let last_user_content = req
                .messages
                .iter()
                .rev()
                .find(|m| m.role == crate::types::Role::User)
                .map(|m| m.content.as_str())
                .unwrap_or("");
            format!(
                "[mock:{}:{:?}] echo: {}",
                req.label, req.tier, last_user_content
            )
        });

        let input_tokens = req.system.len() as u32
            + req
                .messages
                .iter()
                .map(|m| m.content.len() as u32)
                .sum::<u32>();
        let output_tokens = text.len() as u32;

        Ok(CompletionResponse {
            stop: crate::types::StopReason::Complete,
            text,
            model: Self::model_for(req.tier),
            usage: Usage {
                input_tokens,
                output_tokens,
                ..Default::default()
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Message, Role};
    use rust_decimal::Decimal;

    fn req(label: &str, tier: Tier, content: &str) -> CompletionRequest {
        CompletionRequest {
            tier,
            system: "sys".to_string(),
            messages: vec![Message {
                cache: false,
                role: Role::User,
                content: content.to_string(),
            }],
            max_tokens: 256,
            temperature: Decimal::ZERO,
            label: label.to_string(),
        }
    }

    #[tokio::test]
    async fn same_request_twice_returns_an_identical_response() {
        let provider = MockProvider::default();
        let request = req("analyst", Tier::Cheap, "analyze AAPL");

        let first = provider.complete(&request).await.unwrap();
        let second = provider.complete(&request).await.unwrap();

        assert_eq!(first, second);
    }

    #[tokio::test]
    async fn default_echo_is_a_pure_function_of_label_tier_and_last_message() {
        let provider = MockProvider::default();
        let a = provider
            .complete(&req("analyst", Tier::Cheap, "analyze AAPL"))
            .await
            .unwrap();
        let b = provider
            .complete(&req("architect", Tier::Cheap, "analyze AAPL"))
            .await
            .unwrap();
        let c = provider
            .complete(&req("analyst", Tier::Frontier, "analyze AAPL"))
            .await
            .unwrap();

        assert_ne!(a.text, b.text, "different label must change the echo");
        assert_ne!(a.text, c.text, "different tier must change the echo");
        assert!(a.text.contains("analyze AAPL"));
    }

    #[tokio::test]
    async fn a_registered_fixture_is_returned_verbatim() {
        let provider = MockProvider::default().with_fixture(
            "risk-critic",
            Tier::Frontier,
            "R:R 2.1, max loss 1.0%",
        );
        let resp = provider
            .complete(&req("risk-critic", Tier::Frontier, "ignored"))
            .await
            .unwrap();
        assert_eq!(resp.text, "R:R 2.1, max loss 1.0%");
    }

    #[tokio::test]
    async fn usage_is_a_deterministic_function_of_input_and_output_length() {
        let provider = MockProvider::default().with_fixture("x", Tier::Cheap, "abcde");
        let request = req("x", Tier::Cheap, "1234567890"); // system "sys" (3) + content (10) = 13
        let resp = provider.complete(&request).await.unwrap();

        assert_eq!(resp.usage.input_tokens, 13);
        assert_eq!(resp.usage.output_tokens, 5); // "abcde".len()
        assert_eq!(resp.model, ModelId("mock-cheap".to_string()));
    }
}
