//! Anthropic Messages API provider. Wired but gated OFF by default — only
//! constructed by `gate::provider_from_env` when `LLM_PROVIDER=anthropic`
//! AND `LLM_LIVE_ENABLED=true` AND `ANTHROPIC_API_KEY` is present. The key
//! lives only in the `x-api-key` header: this type intentionally has no
//! `#[derive(Debug)]`, and no `LlmError` variant ever carries it.

use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};

use crate::error::LlmError;
use crate::http::HttpTimeouts;
use crate::provider::Provider;
use crate::types::{role_str, CompletionRequest, CompletionResponse, ModelId, Role, Tier, Usage};

pub struct AnthropicProvider {
    http: reqwest::Client,
    api_key: String,
    base_url: String,
    model_frontier: String,
    model_cheap: String,
}

impl AnthropicProvider {
    /// Builds from env: `ANTHROPIC_API_BASE_URL`, `ANTHROPIC_MODEL_FRONTIER`,
    /// `ANTHROPIC_MODEL_CHEAP` (dev-safe defaults). `api_key` is supplied by
    /// the gate, which already read `ANTHROPIC_API_KEY`.
    pub fn new(api_key: String) -> Self {
        Self::with_config(
            api_key,
            common::config::env_or("ANTHROPIC_API_BASE_URL", "https://api.anthropic.com"),
            common::config::env_or("ANTHROPIC_MODEL_FRONTIER", "claude-opus-4-5"),
            common::config::env_or("ANTHROPIC_MODEL_CHEAP", "claude-haiku-4-5"),
        )
    }

    /// Explicit-config constructor — the only way tests point this at a
    /// local stub server instead of the real Anthropic host.
    pub fn with_config(
        api_key: String,
        base_url: String,
        model_frontier: String,
        model_cheap: String,
    ) -> Self {
        Self {
            http: HttpTimeouts::from_env().client(),
            api_key,
            base_url,
            model_frontier,
            model_cheap,
        }
    }

    /// Replace the env-derived HTTP bounds (#102). Tests use it to make a
    /// stalled server fail in milliseconds rather than minutes.
    pub fn with_timeouts(mut self, timeouts: HttpTimeouts) -> Self {
        self.http = timeouts.client();
        self
    }

    fn model_for(&self, tier: Tier) -> &str {
        match tier {
            Tier::Frontier => &self.model_frontier,
            Tier::Cheap => &self.model_cheap,
        }
    }
}

#[derive(Serialize)]
struct WireMessage<'a> {
    role: &'a str,
    content: &'a str,
}

#[derive(Serialize)]
struct AnthropicRequest<'a> {
    model: &'a str,
    max_tokens: u32,
    system: &'a str,
    messages: Vec<WireMessage<'a>>,
    temperature: f64,
}

#[derive(Deserialize)]
struct AnthropicContentBlock {
    #[serde(default)]
    text: String,
}

#[derive(Deserialize)]
struct AnthropicUsage {
    input_tokens: u32,
    output_tokens: u32,
}

#[derive(Deserialize)]
struct AnthropicResponse {
    content: Vec<AnthropicContentBlock>,
    model: String,
    usage: AnthropicUsage,
}

impl Provider for AnthropicProvider {
    async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LlmError> {
        let messages: Vec<WireMessage> = req
            .messages
            .iter()
            .filter(|m| m.role != Role::System)
            .map(|m| WireMessage {
                role: role_str(m.role),
                content: &m.content,
            })
            .collect();

        let body = AnthropicRequest {
            model: self.model_for(req.tier),
            max_tokens: req.max_tokens,
            system: &req.system,
            messages,
            temperature: req.temperature.to_f64().unwrap_or(1.0),
        };

        let url = format!("{}/v1/messages", self.base_url.trim_end_matches('/'));
        let resp = self
            .http
            .post(&url)
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", "2023-06-01")
            .json(&body)
            .send()
            .await?;

        let status = resp.status();
        let text = resp.text().await?;
        if status.as_u16() == 429 {
            return Err(LlmError::Throttled);
        }
        if !status.is_success() {
            return Err(LlmError::Status(status.as_u16(), text));
        }

        let parsed: AnthropicResponse =
            serde_json::from_str(&text).map_err(|e| LlmError::Parse(e.to_string()))?;
        let joined_text = parsed
            .content
            .into_iter()
            .map(|b| b.text)
            .collect::<String>();

        Ok(CompletionResponse {
            text: joined_text,
            model: ModelId(parsed.model),
            usage: Usage {
                input_tokens: parsed.usage.input_tokens,
                output_tokens: parsed.usage.output_tokens,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Message;
    use axum::{routing::post, Json, Router};
    use rust_decimal::Decimal;
    use std::sync::{Arc, Mutex};

    async fn spawn_stub(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }

    fn sample_req() -> CompletionRequest {
        CompletionRequest {
            tier: Tier::Frontier,
            system: "you are a strategy analyst".to_string(),
            messages: vec![Message {
                role: Role::User,
                content: "analyze AAPL".to_string(),
            }],
            max_tokens: 512,
            temperature: Decimal::new(2, 1),
            label: "analyst".to_string(),
        }
    }

    #[tokio::test]
    async fn complete_sends_the_key_header_the_resolved_model_and_parses_the_reply() {
        let captured: Arc<Mutex<Option<(String, serde_json::Value)>>> = Arc::new(Mutex::new(None));
        let captured2 = captured.clone();
        let app = Router::new().route(
            "/v1/messages",
            post(
                move |headers: axum::http::HeaderMap, Json(body): Json<serde_json::Value>| {
                    let captured = captured2.clone();
                    async move {
                        let key = headers
                            .get("x-api-key")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or_default()
                            .to_string();
                        *captured.lock().unwrap() = Some((key, body));
                        Json(serde_json::json!({
                            "content": [{"type": "text", "text": "hello from anthropic"}],
                            "model": "claude-opus-4-5",
                            "usage": {"input_tokens": 10, "output_tokens": 3}
                        }))
                    }
                },
            ),
        );
        let base = spawn_stub(app).await;
        let provider = AnthropicProvider::with_config(
            "test-key".to_string(),
            base,
            "claude-opus-4-5".to_string(),
            "claude-haiku-4-5".to_string(),
        );

        let resp = provider.complete(&sample_req()).await.unwrap();

        assert_eq!(resp.text, "hello from anthropic");
        assert_eq!(resp.model, ModelId("claude-opus-4-5".to_string()));
        assert_eq!(resp.usage.input_tokens, 10);
        assert_eq!(resp.usage.output_tokens, 3);

        let (key, body) = captured.lock().unwrap().take().unwrap();
        assert_eq!(key, "test-key");
        assert_eq!(body["model"], "claude-opus-4-5");
        assert_eq!(body["system"], "you are a strategy analyst");
        assert_eq!(body["messages"][0]["role"], "user");
        assert_eq!(body["messages"][0]["content"], "analyze AAPL");
    }

    #[tokio::test]
    async fn complete_maps_429_to_throttled() {
        let app = Router::new().route(
            "/v1/messages",
            post(|| async { (axum::http::StatusCode::TOO_MANY_REQUESTS, "slow down") }),
        );
        let base = spawn_stub(app).await;
        let provider = AnthropicProvider::with_config(
            "k".to_string(),
            base,
            "m".to_string(),
            "m2".to_string(),
        );

        let err = provider.complete(&sample_req()).await.unwrap_err();
        assert!(matches!(err, LlmError::Throttled));
    }

    #[tokio::test]
    async fn complete_surfaces_a_non_2xx_non_429_status_as_status_error() {
        let app = Router::new().route(
            "/v1/messages",
            post(|| async { (axum::http::StatusCode::BAD_GATEWAY, "vendor down") }),
        );
        let base = spawn_stub(app).await;
        let provider = AnthropicProvider::with_config(
            "k".to_string(),
            base,
            "m".to_string(),
            "m2".to_string(),
        );

        let err = provider.complete(&sample_req()).await.unwrap_err();
        assert!(matches!(err, LlmError::Status(502, _)));
    }

    /// #102: a vendor that accepts the connection and never answers must fail
    /// the call, not hang the factory. The outer 5s guard is only there so a
    /// regression FAILS instead of hanging the test run.
    #[tokio::test]
    async fn a_stalled_vendor_times_out_instead_of_hanging() {
        let base = crate::http::testing::spawn_silent_server().await;
        let provider = AnthropicProvider::with_config(
            "k".to_string(),
            base,
            "m".to_string(),
            "m2".to_string(),
        )
        .with_timeouts(HttpTimeouts {
            request: std::time::Duration::from_millis(300),
            connect: std::time::Duration::from_secs(1),
        });

        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            provider.complete(&sample_req()),
        )
        .await
        .expect("complete() hung on a stalled vendor: no HTTP timeout");

        match outcome {
            Err(LlmError::Http(e)) => assert!(e.is_timeout(), "expected a timeout, got {e}"),
            Err(other) => panic!("expected LlmError::Http(timeout), got {other}"),
            Ok(_) => panic!("a server that never answers produced a completion"),
        }
    }
}
