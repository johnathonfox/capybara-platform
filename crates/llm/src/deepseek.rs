//! DeepSeek provider — OpenAI-compatible chat-completions wire format on a
//! US host (ADR-13: DeepSeek first-party demoted; legacy `deepseek-chat`/
//! `reasoner` ids retire 2026-07-24, so the default model ids below are
//! pinned to the V4 line). Wired but gated OFF by default, same posture as
//! `AnthropicProvider`: no `#[derive(Debug)]`, key never in an `LlmError`.

use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};

use crate::error::LlmError;
use crate::provider::Provider;
use crate::types::{role_str, CompletionRequest, CompletionResponse, ModelId, Tier, Usage};

pub struct DeepSeekProvider {
    http: reqwest::Client,
    api_key: String,
    base_url: String,
    model_frontier: String,
    model_cheap: String,
}

impl DeepSeekProvider {
    /// Builds from env: `DEEPSEEK_API_BASE_URL`, `DEEPSEEK_MODEL_FRONTIER`,
    /// `DEEPSEEK_MODEL_CHEAP`. `api_key` is supplied by the gate, which
    /// already read `DEEPSEEK_API_KEY`.
    pub fn new(api_key: String) -> Self {
        Self::with_config(
            api_key,
            common::config::env_or("DEEPSEEK_API_BASE_URL", "https://api.deepseek.com"),
            // VENDOR-CONTROLLED NAMES, and they drift. `deepseek-v4-reasoner`
            // / `deepseek-v4-chat` were correct when written and were rejected
            // on 2026-08-19 with "the supported API model names are
            // deepseek-v4-pro or deepseek-v4-flash". The failure is a 400 on
            // every call, so it is loud — but it only surfaces when this
            // provider is actually selected, which is rare enough that the
            // defaults can rot unnoticed between uses.
            common::config::env_or("DEEPSEEK_MODEL_FRONTIER", "deepseek-v4-pro"),
            common::config::env_or("DEEPSEEK_MODEL_CHEAP", "deepseek-v4-flash"),
        )
    }

    /// Explicit-config constructor — points at a local stub server in tests.
    pub fn with_config(
        api_key: String,
        base_url: String,
        model_frontier: String,
        model_cheap: String,
    ) -> Self {
        Self {
            http: reqwest::Client::new(),
            api_key,
            base_url,
            model_frontier,
            model_cheap,
        }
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
struct DeepSeekRequest<'a> {
    model: &'a str,
    max_tokens: u32,
    temperature: f64,
    messages: Vec<WireMessage<'a>>,
}

#[derive(Deserialize)]
struct DeepSeekChoiceMessage {
    #[serde(default)]
    content: String,
}

#[derive(Deserialize)]
struct DeepSeekChoice {
    message: DeepSeekChoiceMessage,
}

#[derive(Deserialize)]
struct DeepSeekUsage {
    prompt_tokens: u32,
    completion_tokens: u32,
}

#[derive(Deserialize)]
struct DeepSeekResponse {
    choices: Vec<DeepSeekChoice>,
    model: String,
    usage: DeepSeekUsage,
}

impl Provider for DeepSeekProvider {
    async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LlmError> {
        let mut messages = Vec::with_capacity(req.messages.len() + 1);
        if !req.system.is_empty() {
            messages.push(WireMessage {
                role: "system",
                content: &req.system,
            });
        }
        messages.extend(req.messages.iter().map(|m| WireMessage {
            role: role_str(m.role),
            content: &m.content,
        }));

        let body = DeepSeekRequest {
            model: self.model_for(req.tier),
            max_tokens: req.max_tokens,
            temperature: req.temperature.to_f64().unwrap_or(1.0),
            messages,
        };

        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let resp = self
            .http
            .post(&url)
            .bearer_auth(&self.api_key)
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

        let parsed: DeepSeekResponse =
            serde_json::from_str(&text).map_err(|e| LlmError::Parse(e.to_string()))?;
        let Some(choice) = parsed.choices.into_iter().next() else {
            return Err(LlmError::EmptyResponse);
        };

        Ok(CompletionResponse {
            text: choice.message.content,
            model: ModelId(parsed.model),
            usage: Usage {
                input_tokens: parsed.usage.prompt_tokens,
                output_tokens: parsed.usage.completion_tokens,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Message, Role};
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
            tier: Tier::Cheap,
            system: "you are a strategy analyst".to_string(),
            messages: vec![Message {
                role: Role::User,
                content: "analyze BTC".to_string(),
            }],
            max_tokens: 256,
            temperature: Decimal::ZERO,
            label: "analyst".to_string(),
        }
    }

    #[tokio::test]
    async fn complete_sends_bearer_auth_the_system_message_and_parses_the_reply() {
        let captured: Arc<Mutex<Option<(String, serde_json::Value)>>> = Arc::new(Mutex::new(None));
        let captured2 = captured.clone();
        let app = Router::new().route(
            "/chat/completions",
            post(
                move |headers: axum::http::HeaderMap, Json(body): Json<serde_json::Value>| {
                    let captured = captured2.clone();
                    async move {
                        let auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or_default()
                            .to_string();
                        *captured.lock().unwrap() = Some((auth, body));
                        Json(serde_json::json!({
                            "choices": [{"message": {"content": "hello from deepseek"}}],
                            "model": "deepseek-v4-chat",
                            "usage": {"prompt_tokens": 8, "completion_tokens": 4}
                        }))
                    }
                },
            ),
        );
        let base = spawn_stub(app).await;
        let provider = DeepSeekProvider::with_config(
            "ds-test-key".to_string(),
            base,
            "deepseek-v4-reasoner".to_string(),
            "deepseek-v4-chat".to_string(),
        );

        let resp = provider.complete(&sample_req()).await.unwrap();

        assert_eq!(resp.text, "hello from deepseek");
        assert_eq!(resp.model, ModelId("deepseek-v4-chat".to_string()));
        assert_eq!(resp.usage.input_tokens, 8);
        assert_eq!(resp.usage.output_tokens, 4);

        let (auth, body) = captured.lock().unwrap().take().unwrap();
        assert_eq!(auth, "Bearer ds-test-key");
        assert_eq!(body["model"], "deepseek-v4-chat");
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][1]["role"], "user");
        assert_eq!(body["messages"][1]["content"], "analyze BTC");
    }

    #[tokio::test]
    async fn complete_maps_429_to_throttled() {
        let app = Router::new().route(
            "/chat/completions",
            post(|| async { (axum::http::StatusCode::TOO_MANY_REQUESTS, "slow down") }),
        );
        let base = spawn_stub(app).await;
        let provider =
            DeepSeekProvider::with_config("k".to_string(), base, "m".to_string(), "m2".to_string());

        let err = provider.complete(&sample_req()).await.unwrap_err();
        assert!(matches!(err, LlmError::Throttled));
    }

    #[tokio::test]
    async fn complete_treats_an_empty_choices_array_as_empty_response() {
        let app = Router::new().route(
            "/chat/completions",
            post(|| async {
                Json(serde_json::json!({
                    "choices": [],
                    "model": "deepseek-v4-chat",
                    "usage": {"prompt_tokens": 1, "completion_tokens": 0}
                }))
            }),
        );
        let base = spawn_stub(app).await;
        let provider =
            DeepSeekProvider::with_config("k".to_string(), base, "m".to_string(), "m2".to_string());

        let err = provider.complete(&sample_req()).await.unwrap_err();
        assert!(matches!(err, LlmError::EmptyResponse));
    }
}
