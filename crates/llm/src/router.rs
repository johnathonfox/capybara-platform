//! The `Router` (design doc Component 4): applies a per-tier token floor
//! (reasoning models return empty strings on a tiny budget), retries
//! `Throttled` errors with backoff via an injected `Sleeper`, then strips
//! chain-of-thought leakage from the response. Cost metering is added in
//! Task 6. Generic over `P: Provider, S: Sleeper` — never `dyn` (see
//! `provider.rs`).

use std::time::Duration;

use crate::cot::strip_cot;
use crate::error::LlmError;
use crate::provider::Provider;
use crate::sleeper::Sleeper;
use crate::types::{CompletionRequest, CompletionResponse, Tier};

#[derive(Debug, Clone, PartialEq)]
pub struct RouterConfig {
    pub token_floor_frontier: u32,
    pub token_floor_cheap: u32,
    pub max_retries: u32,
    pub retry_backoff_ms: u64,
    pub cot_start: String,
    pub cot_end: String,
}

impl RouterConfig {
    pub fn from_env() -> Self {
        Self {
            token_floor_frontier: common::config::env_parse("LLM_TOKEN_FLOOR_FRONTIER", 1024u32),
            token_floor_cheap: common::config::env_parse("LLM_TOKEN_FLOOR_CHEAP", 256u32),
            max_retries: common::config::env_parse("LLM_MAX_RETRIES", 3u32),
            retry_backoff_ms: common::config::env_parse("LLM_RETRY_BACKOFF_MS", 500u64),
            cot_start: common::config::env_or("LLM_COT_START_MARKER", "<think>"),
            cot_end: common::config::env_or("LLM_COT_END_MARKER", "</think>"),
        }
    }

    fn token_floor(&self, tier: Tier) -> u32 {
        match tier {
            Tier::Frontier => self.token_floor_frontier,
            Tier::Cheap => self.token_floor_cheap,
        }
    }
}

pub struct Router<P: Provider, S: Sleeper> {
    provider: P,
    config: RouterConfig,
    sleeper: S,
}

impl<P: Provider, S: Sleeper> Router<P, S> {
    pub fn new(provider: P, config: RouterConfig, sleeper: S) -> Self {
        Self {
            provider,
            config,
            sleeper,
        }
    }

    pub async fn complete(
        &self,
        mut req: CompletionRequest,
    ) -> Result<CompletionResponse, LlmError> {
        let floor = self.config.token_floor(req.tier);
        if req.max_tokens < floor {
            req.max_tokens = floor;
        }

        let mut attempt = 0u32;
        let resp = loop {
            match self.provider.complete(&req).await {
                Ok(resp) => break resp,
                Err(LlmError::Throttled) if attempt < self.config.max_retries => {
                    attempt += 1;
                    self.sleeper
                        .sleep(Duration::from_millis(
                            self.config.retry_backoff_ms * attempt as u64,
                        ))
                        .await;
                }
                Err(e) => return Err(e),
            }
        };

        let cleaned = strip_cot(&resp.text, &self.config.cot_start, &self.config.cot_end)
            .trim()
            .to_string();
        if cleaned.is_empty() {
            return Err(LlmError::EmptyResponse);
        }

        Ok(CompletionResponse {
            text: cleaned,
            model: resp.model,
            usage: resp.usage,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sleeper::NoopSleeper;
    use crate::types::{Message, ModelId, Role, Usage};
    use rust_decimal::Decimal;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    fn test_config() -> RouterConfig {
        RouterConfig {
            token_floor_frontier: 1024,
            token_floor_cheap: 256,
            max_retries: 3,
            retry_backoff_ms: 0,
            cot_start: "<think>".to_string(),
            cot_end: "</think>".to_string(),
        }
    }

    fn req(tier: Tier, max_tokens: u32) -> CompletionRequest {
        CompletionRequest {
            tier,
            system: "sys".to_string(),
            messages: vec![Message {
                role: Role::User,
                content: "ping".to_string(),
            }],
            max_tokens,
            temperature: Decimal::ZERO,
            label: "test".to_string(),
        }
    }

    fn ok_response(text: &str) -> CompletionResponse {
        CompletionResponse {
            text: text.to_string(),
            model: ModelId("test-model".to_string()),
            usage: Usage {
                input_tokens: 5,
                output_tokens: 5,
            },
        }
    }

    /// Records the `max_tokens` it was called with and always succeeds —
    /// proves the floor was actually applied to the request the provider saw.
    struct CapturingProvider {
        seen_max_tokens: Mutex<Vec<u32>>,
        reply_text: String,
    }

    impl Provider for CapturingProvider {
        async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LlmError> {
            self.seen_max_tokens.lock().unwrap().push(req.max_tokens);
            Ok(ok_response(&self.reply_text))
        }
    }

    /// Returns a scripted sequence of results, one per call — used to drive
    /// the retry and CoT-leak scenarios deterministically. Also counts calls
    /// so tests can assert a non-throttle error triggers exactly one attempt
    /// (no retry).
    struct ScriptedProvider {
        responses: Mutex<VecDeque<Result<CompletionResponse, LlmError>>>,
        call_count: Mutex<u32>,
    }

    impl ScriptedProvider {
        fn new(responses: Vec<Result<CompletionResponse, LlmError>>) -> Self {
            Self {
                responses: Mutex::new(responses.into()),
                call_count: Mutex::new(0),
            }
        }

        fn calls(&self) -> u32 {
            *self.call_count.lock().unwrap()
        }
    }

    impl Provider for ScriptedProvider {
        async fn complete(&self, _req: &CompletionRequest) -> Result<CompletionResponse, LlmError> {
            *self.call_count.lock().unwrap() += 1;
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .expect("no more scripted responses")
        }
    }

    #[tokio::test]
    async fn token_floor_raises_max_tokens_below_the_configured_floor() {
        let provider = CapturingProvider {
            seen_max_tokens: Mutex::new(vec![]),
            reply_text: "ok".to_string(),
        };
        let router = Router::new(provider, test_config(), NoopSleeper);

        router.complete(req(Tier::Frontier, 10)).await.unwrap();

        assert_eq!(router.provider.seen_max_tokens.lock().unwrap()[0], 1024);
    }

    #[tokio::test]
    async fn token_floor_leaves_max_tokens_untouched_when_already_at_or_above_the_floor() {
        let provider = CapturingProvider {
            seen_max_tokens: Mutex::new(vec![]),
            reply_text: "ok".to_string(),
        };
        let router = Router::new(provider, test_config(), NoopSleeper);

        router.complete(req(Tier::Cheap, 500)).await.unwrap();

        assert_eq!(router.provider.seen_max_tokens.lock().unwrap()[0], 500);
    }

    #[tokio::test]
    async fn retry_recovers_from_a_single_throttle_then_succeeds() {
        let provider =
            ScriptedProvider::new(vec![Err(LlmError::Throttled), Ok(ok_response("recovered"))]);
        let router = Router::new(provider, test_config(), NoopSleeper);

        let resp = router.complete(req(Tier::Cheap, 256)).await.unwrap();

        assert_eq!(resp.text, "recovered");
        assert_eq!(router.provider.calls(), 2);
    }

    #[tokio::test]
    async fn retry_gives_up_after_max_retries_when_always_throttled() {
        // max_retries = 3 => 1 initial attempt + 3 retries = 4 scripted calls.
        let provider = ScriptedProvider::new(vec![
            Err(LlmError::Throttled),
            Err(LlmError::Throttled),
            Err(LlmError::Throttled),
            Err(LlmError::Throttled),
        ]);
        let router = Router::new(provider, test_config(), NoopSleeper);

        let err = router.complete(req(Tier::Cheap, 256)).await.unwrap_err();

        assert!(matches!(err, LlmError::Throttled));
        assert_eq!(router.provider.calls(), 4);
    }

    #[tokio::test]
    async fn a_non_throttle_error_propagates_immediately_without_retrying() {
        let provider = ScriptedProvider::new(vec![Err(LlmError::Status(500, "boom".to_string()))]);
        let router = Router::new(provider, test_config(), NoopSleeper);

        let err = router.complete(req(Tier::Cheap, 256)).await.unwrap_err();

        assert!(matches!(err, LlmError::Status(500, _)));
        assert_eq!(router.provider.calls(), 1);
    }

    #[tokio::test]
    async fn cot_leak_is_stripped_from_the_response_text() {
        let provider = ScriptedProvider::new(vec![Ok(ok_response(
            "<think>secret plan</think>final answer",
        ))]);
        let router = Router::new(provider, test_config(), NoopSleeper);

        let resp = router.complete(req(Tier::Cheap, 256)).await.unwrap();

        assert_eq!(resp.text, "final answer");
    }

    #[tokio::test]
    async fn a_response_that_strips_to_empty_becomes_empty_response() {
        let provider =
            ScriptedProvider::new(vec![Ok(ok_response("<think>only reasoning</think>"))]);
        let router = Router::new(provider, test_config(), NoopSleeper);

        let err = router.complete(req(Tier::Cheap, 256)).await.unwrap_err();

        assert!(matches!(err, LlmError::EmptyResponse));
    }
}
