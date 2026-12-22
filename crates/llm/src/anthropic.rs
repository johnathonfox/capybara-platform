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
use crate::types::{
    role_str, CompletionRequest, CompletionResponse, Message, ModelId, Role, StopReason, Tier,
    Usage,
};

pub struct AnthropicProvider {
    http: reqwest::Client,
    api_key: String,
    base_url: String,
    model_frontier: String,
    model_cheap: String,
    /// Models that rejected `temperature` with a 400 (newer models deprecate
    /// it, or accept only the default). Learned at runtime so no model list
    /// is hard-coded; such a model is sent requests without the field from
    /// then on.
    no_temperature: std::sync::Mutex<std::collections::HashSet<String>>,
    /// Models that rejected a mid-conversation system message with a 400
    /// (older models). Learned the same way: such a model gets those
    /// instructions folded into the top-level system prompt, which still
    /// works but no longer shares a cached prefix across roles.
    no_mid_system: std::sync::Mutex<std::collections::HashSet<String>>,
}

impl AnthropicProvider {
    /// Builds from env: `ANTHROPIC_API_BASE_URL`, `ANTHROPIC_MODEL_FRONTIER`,
    /// `ANTHROPIC_MODEL_CHEAP` (dev-safe defaults). `api_key` is supplied by
    /// the gate, which already read `ANTHROPIC_API_KEY`.
    pub fn new(api_key: String) -> Self {
        Self::from_reads(api_key, |k| std::env::var(k).ok())
    }

    /// [`Self::new`] over any reader. The gate hands a scoped consumer a
    /// scoped reader, so `IDEA_ANTHROPIC_MODEL_FRONTIER` is read before
    /// `ANTHROPIC_MODEL_FRONTIER` (BACKLOG `SB-3`).
    pub fn from_reads(api_key: String, read: impl Fn(&str) -> Option<String>) -> Self {
        let or = |k: &str, default: &str| read(k).unwrap_or_else(|| default.to_string());
        Self::with_config(
            api_key,
            or("ANTHROPIC_API_BASE_URL", "https://api.anthropic.com"),
            or("ANTHROPIC_MODEL_FRONTIER", "claude-opus-5-6"),
            or("ANTHROPIC_MODEL_CHEAP", "claude-haiku-5-5"),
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
            no_temperature: Default::default(),
            no_mid_system: Default::default(),
        }
    }

    /// Replace the env-derived HTTP bounds (#102). Tests use it to make a
    /// stalled server fail in milliseconds rather than minutes.
    pub fn with_timeouts(mut self, timeouts: HttpTimeouts) -> Self {
        self.http = timeouts.client();
        self
    }

    fn learned(set: &std::sync::Mutex<std::collections::HashSet<String>>, model: &str) -> bool {
        set.lock().map(|m| m.contains(model)).unwrap_or(false)
    }

    fn learn(set: &std::sync::Mutex<std::collections::HashSet<String>>, model: &str) {
        if let Ok(mut m) = set.lock() {
            m.insert(model.to_string());
        }
    }

    /// The model id a tier resolves to (`ANTHROPIC_MODEL_*`).
    pub fn model_for(&self, tier: Tier) -> &str {
        match tier {
            Tier::Frontier => &self.model_frontier,
            Tier::Cheap => &self.model_cheap,
        }
    }
}

#[derive(Serialize)]
struct WireMessage<'a> {
    role: &'a str,
    content: WireContent<'a>,
}

/// A lone message without a breakpoint is sent as a plain string, as it
/// always was; consecutive messages of one role become one turn of text
/// blocks, so a breakpoint can sit between them.
#[derive(Serialize)]
#[serde(untagged)]
enum WireContent<'a> {
    Text(&'a str),
    Blocks(Vec<WireBlock<'a>>),
}

#[derive(Serialize)]
struct WireBlock<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    text: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_control: Option<CacheControl>,
}

/// A prompt-cache breakpoint: the default 5-minute TTL. Each committee run
/// makes its calls back to back, well inside it.
#[derive(Serialize)]
struct CacheControl {
    #[serde(rename = "type")]
    kind: &'static str,
}

/// The API's limit on breakpoints in one request.
const MAX_CACHE_BREAKPOINTS: usize = 4;

/// The request's messages as the Messages API takes them. A `System`
/// message must follow the user content it refers to: it is sent as a
/// mid-conversation system message, after the cached prefix, which is how
/// committee roles share one cached case file.
fn wire_messages<'a>(messages: &[&'a Message]) -> Result<Vec<WireMessage<'a>>, LlmError> {
    let breakpoints = messages.iter().filter(|m| m.cache).count();
    if breakpoints > MAX_CACHE_BREAKPOINTS {
        return Err(LlmError::Misconfig(format!(
            "{breakpoints} cache breakpoints in one request; the API allows {MAX_CACHE_BREAKPOINTS}"
        )));
    }
    let mut out: Vec<WireMessage> = Vec::new();
    for group in messages.chunk_by(|a, b| a.role == b.role) {
        let role = group[0].role;
        if role == Role::System {
            if out.is_empty() {
                return Err(LlmError::Misconfig(
                    "a system message must follow the user content it refers to".to_string(),
                ));
            }
            // Text only, one message each, never a breakpoint.
            out.extend(group.iter().map(|m| WireMessage {
                role: role_str(Role::System),
                content: WireContent::Text(&m.content),
            }));
            continue;
        }
        let content = match group {
            [m] if !m.cache => WireContent::Text(&m.content),
            _ => WireContent::Blocks(
                group
                    .iter()
                    .map(|m| WireBlock {
                        kind: "text",
                        text: &m.content,
                        cache_control: m.cache.then_some(CacheControl { kind: "ephemeral" }),
                    })
                    .collect(),
            ),
        };
        out.push(WireMessage {
            role: role_str(role),
            content,
        });
    }
    Ok(out)
}

#[derive(Serialize)]
struct AnthropicRequest<'a> {
    model: &'a str,
    max_tokens: u32,
    system: &'a str,
    messages: &'a [WireMessage<'a>],
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f64>,
}

/// Whether a 400 body is the API refusing a mid-conversation system message
/// ("role 'system' is not supported on this model").
fn rejects_mid_system(status: u16, body: &str) -> bool {
    let b = body.to_ascii_lowercase();
    status == 400 && b.contains("system") && b.contains("not supported")
}

/// The request for a model that takes no mid-conversation system message:
/// those instructions are appended to the top-level system prompt.
fn fold_system(req: &CompletionRequest) -> (String, Vec<&Message>) {
    let mut system = req.system.clone();
    for m in req.messages.iter().filter(|m| m.role == Role::System) {
        system.push_str("\n\n");
        system.push_str(&m.content);
    }
    let rest = req
        .messages
        .iter()
        .filter(|m| m.role != Role::System)
        .collect();
    (system, rest)
}

/// Whether a 400 body is the API refusing the `temperature` parameter, in
/// any wording: Opus 5.5 calls it deprecated, Haiku 5.5 accepts only the
/// default. Only `temperature` is ever sent among the sampling fields.
fn rejects_temperature(status: u16, body: &str) -> bool {
    status == 400 && body.to_ascii_lowercase().contains("temperature")
}

/// One content block. Only `text` blocks are the answer: a model with
/// adaptive thinking (Haiku 5.5 by default) starts with `thinking` blocks.
#[derive(Deserialize)]
struct AnthropicContentBlock {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    text: String,
}

#[derive(Deserialize)]
struct AnthropicStopDetails {
    #[serde(default)]
    category: Option<String>,
}

#[derive(Deserialize)]
struct AnthropicUsage {
    input_tokens: u32,
    output_tokens: u32,
    #[serde(default)]
    cache_creation_input_tokens: Option<u32>,
    #[serde(default)]
    cache_read_input_tokens: Option<u32>,
}

#[derive(Deserialize)]
struct AnthropicResponse {
    content: Vec<AnthropicContentBlock>,
    model: String,
    usage: AnthropicUsage,
    #[serde(default)]
    stop_reason: Option<String>,
    #[serde(default)]
    stop_details: Option<AnthropicStopDetails>,
}

/// The vendor's stop reason, as the router reads it. Anything not named
/// here (`end_turn`, `stop_sequence`, a future value) ended normally.
fn stop_reason(reason: Option<&str>, details: Option<AnthropicStopDetails>) -> StopReason {
    match reason {
        Some("max_tokens") => StopReason::MaxTokens,
        Some("refusal") => StopReason::Refusal {
            category: details.and_then(|d| d.category),
        },
        _ => StopReason::Complete,
    }
}

impl Provider for AnthropicProvider {
    async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LlmError> {
        let model = self.model_for(req.tier);
        let mut send_temperature = !Self::learned(&self.no_temperature, model);
        let has_mid_system = req.messages.iter().any(|m| m.role == Role::System);
        let mut fold = has_mid_system && Self::learned(&self.no_mid_system, model);
        let url = format!("{}/v1/messages", self.base_url.trim_end_matches('/'));
        let text = loop {
            let (system, kept) = if fold {
                fold_system(req)
            } else {
                (req.system.clone(), req.messages.iter().collect())
            };
            let messages = wire_messages(&kept)?;
            let body = AnthropicRequest {
                model,
                max_tokens: req.max_tokens,
                system: &system,
                messages: &messages,
                temperature: send_temperature.then(|| req.temperature.to_f64().unwrap_or(1.0)),
            };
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
            if send_temperature && rejects_temperature(status.as_u16(), &text) {
                tracing::info!(
                    model,
                    "anthropic: model rejects temperature; omitting it from now on"
                );
                Self::learn(&self.no_temperature, model);
                send_temperature = false;
                continue;
            }
            if has_mid_system && !fold && rejects_mid_system(status.as_u16(), &text) {
                tracing::info!(
                    model,
                    "anthropic: model rejects mid-conversation system messages; folding them \
                     into the system prompt from now on"
                );
                Self::learn(&self.no_mid_system, model);
                fold = true;
                continue;
            }
            if !status.is_success() {
                return Err(LlmError::Status(status.as_u16(), text));
            }
            break text;
        };

        let parsed: AnthropicResponse =
            serde_json::from_str(&text).map_err(|e| LlmError::Parse(e.to_string()))?;
        let joined_text = parsed
            .content
            .into_iter()
            .filter(|b| b.kind == "text")
            .map(|b| b.text)
            .collect::<String>();

        // Ok even for a refusal or an exhausted budget: the call was billed,
        // so the budget ledger must charge it; the router names the error.
        Ok(CompletionResponse {
            text: joined_text,
            model: ModelId(parsed.model),
            usage: Usage {
                input_tokens: parsed.usage.input_tokens,
                output_tokens: parsed.usage.output_tokens,
                cache_write_tokens: parsed.usage.cache_creation_input_tokens.unwrap_or(0),
                cache_read_tokens: parsed.usage.cache_read_input_tokens.unwrap_or(0),
            },
            stop: stop_reason(parsed.stop_reason.as_deref(), parsed.stop_details),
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
                cache: false,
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
    async fn a_model_that_rejects_temperature_is_retried_without_it_and_remembered() {
        let bodies: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let bodies2 = bodies.clone();
        let app = Router::new().route(
            "/v1/messages",
            post(move |Json(body): Json<serde_json::Value>| {
                let bodies = bodies2.clone();
                async move {
                    let has_temp = body.get("temperature").is_some();
                    bodies.lock().unwrap().push(body);
                    if has_temp {
                        (
                            axum::http::StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({"type": "error", "error": {
                                "type": "invalid_request_error",
                                "message": "`temperature` is deprecated for this model."}})),
                        )
                    } else {
                        (
                            axum::http::StatusCode::OK,
                            Json(serde_json::json!({
                                "content": [{"type": "text", "text": "ok"}],
                                "model": "claude-new",
                                "usage": {"input_tokens": 1, "output_tokens": 1}
                            })),
                        )
                    }
                }
            }),
        );
        let base = spawn_stub(app).await;
        let provider = AnthropicProvider::with_config(
            "k".to_string(),
            base,
            "claude-new".to_string(),
            "claude-haiku-4-5".to_string(),
        );
        assert_eq!(provider.complete(&sample_req()).await.unwrap().text, "ok");
        assert_eq!(provider.complete(&sample_req()).await.unwrap().text, "ok");
        let b = bodies.lock().unwrap();
        // First call: with, refused; retried without. Second call: without.
        assert_eq!(b.len(), 3);
        assert!(b[0].get("temperature").is_some());
        assert!(b[1].get("temperature").is_none());
        assert!(b[2].get("temperature").is_none());
    }

    #[tokio::test]
    async fn other_400s_are_not_retried() {
        let app = Router::new().route(
            "/v1/messages",
            post(|| async {
                (
                    axum::http::StatusCode::BAD_REQUEST,
                    "{\"error\":{\"message\":\"max_tokens too large\"}}",
                )
            }),
        );
        let base = spawn_stub(app).await;
        let provider =
            AnthropicProvider::with_config("k".to_string(), base, "m".to_string(), "m".to_string());
        let err = provider.complete(&sample_req()).await.unwrap_err();
        assert!(matches!(err, LlmError::Status(400, _)));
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

    /// A stub that answers every call with `reply` and records each body.
    async fn stub_replying(
        reply: serde_json::Value,
    ) -> (String, Arc<Mutex<Vec<serde_json::Value>>>) {
        let bodies: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let seen = bodies.clone();
        let app = Router::new().route(
            "/v1/messages",
            post(move |Json(body): Json<serde_json::Value>| {
                let seen = seen.clone();
                let reply = reply.clone();
                async move {
                    seen.lock().unwrap().push(body);
                    Json(reply)
                }
            }),
        );
        (spawn_stub(app).await, bodies)
    }

    fn cheap_req() -> CompletionRequest {
        CompletionRequest {
            tier: Tier::Cheap,
            ..sample_req()
        }
    }

    /// Haiku 5.5 thinks by default: the answer is the text after any
    /// `thinking` blocks, which carry no text of their own.
    #[tokio::test]
    async fn the_cheap_tier_reads_only_text_blocks_after_thinking() {
        let (base, bodies) = stub_replying(serde_json::json!({
            "content": [
                {"type": "thinking", "thinking": "", "signature": "sig"},
                // A block type this client does not know, carrying a `text`
                // key: never part of the answer (fails without the filter).
                {"type": "future_block", "text": "not the answer "},
                {"type": "text", "text": "the answer"}
            ],
            "model": "claude-haiku-5-5",
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 12, "output_tokens": 40}
        }))
        .await;
        let provider = AnthropicProvider::with_config(
            "k".to_string(),
            base,
            "claude-opus-5-5".to_string(),
            "claude-haiku-5-5".to_string(),
        );
        let resp = provider.complete(&cheap_req()).await.unwrap();
        assert_eq!(resp.text, "the answer");
        assert_eq!(resp.stop, StopReason::Complete);
        assert_eq!(resp.usage.output_tokens, 40, "thinking is billed as output");
        assert_eq!(bodies.lock().unwrap()[0]["model"], "claude-haiku-5-5");
    }

    /// Haiku 5.5 accepts only the default temperature. Whatever the 400 says,
    /// the call is retried without the field, and the model remembered.
    #[tokio::test]
    async fn a_temperature_400_in_any_wording_is_retried_without_it() {
        let bodies: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let seen = bodies.clone();
        let app = Router::new().route(
            "/v1/messages",
            post(move |Json(body): Json<serde_json::Value>| {
                let seen = seen.clone();
                async move {
                    let has_temp = body.get("temperature").is_some();
                    seen.lock().unwrap().push(body);
                    if has_temp {
                        (
                            axum::http::StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({"type": "error", "error": {
                                "type": "invalid_request_error",
                                "message": "temperature: only the default value is supported for this model"}})),
                        )
                    } else {
                        (
                            axum::http::StatusCode::OK,
                            Json(serde_json::json!({
                                "content": [{"type": "text", "text": "ok"}],
                                "model": "claude-haiku-5-5",
                                "usage": {"input_tokens": 1, "output_tokens": 1}
                            })),
                        )
                    }
                }
            }),
        );
        let base = spawn_stub(app).await;
        let provider = AnthropicProvider::with_config(
            "k".to_string(),
            base,
            "claude-opus-5-5".to_string(),
            "claude-haiku-5-5".to_string(),
        );
        assert_eq!(provider.complete(&cheap_req()).await.unwrap().text, "ok");
        assert_eq!(provider.complete(&cheap_req()).await.unwrap().text, "ok");
        let b = bodies.lock().unwrap();
        assert_eq!(b.len(), 3);
        assert!(b[0].get("temperature").is_some());
        assert!(b[1].get("temperature").is_none());
        assert!(b[2].get("temperature").is_none());
    }

    /// The committee's shape: one cached case file in blocks, then the role's
    /// instructions as a mid-conversation system message. The usage reports
    /// what was written to and read from the cache.
    #[tokio::test]
    async fn cached_blocks_and_a_trailing_system_message_go_out_as_the_api_takes_them() {
        let (base, bodies) = stub_replying(serde_json::json!({
            "content": [{"type": "text", "text": "ok"}],
            "model": "claude-opus-5-5",
            "usage": {"input_tokens": 40, "output_tokens": 9,
                      "cache_creation_input_tokens": 300, "cache_read_input_tokens": 1800}
        }))
        .await;
        let provider = AnthropicProvider::with_config(
            "k".to_string(),
            base,
            "claude-opus-5-5".to_string(),
            "claude-haiku-5-5".to_string(),
        );
        let req = CompletionRequest {
            system: "shared committee preamble".to_string(),
            messages: vec![
                Message::user("case file").cached(),
                Message::user("bull case").cached(),
                Message::user("proposed idea"),
                Message::system("you are the risk manager"),
            ],
            ..sample_req()
        };
        let resp = provider.complete(&req).await.unwrap();
        assert_eq!(
            resp.usage,
            Usage {
                input_tokens: 40,
                output_tokens: 9,
                cache_write_tokens: 300,
                cache_read_tokens: 1800,
            }
        );
        assert_eq!(resp.usage.total_input(), 2140);
        let body = bodies.lock().unwrap()[0].clone();
        assert_eq!(body["system"], "shared committee preamble");
        assert_eq!(
            body["messages"],
            serde_json::json!([
                {"role": "user", "content": [
                    {"type": "text", "text": "case file", "cache_control": {"type": "ephemeral"}},
                    {"type": "text", "text": "bull case", "cache_control": {"type": "ephemeral"}},
                    {"type": "text", "text": "proposed idea"}
                ]},
                {"role": "system", "content": "you are the risk manager"}
            ])
        );
    }

    /// A reply without the cache fields (an older model, or no caching)
    /// reads as no cache use.
    #[tokio::test]
    async fn a_reply_without_cache_fields_reads_as_none() {
        let (base, _) = stub_replying(serde_json::json!({
            "content": [{"type": "text", "text": "ok"}],
            "model": "m",
            "usage": {"input_tokens": 7, "output_tokens": 2,
                      "cache_creation_input_tokens": null}
        }))
        .await;
        let provider =
            AnthropicProvider::with_config("k".to_string(), base, "m".to_string(), "m".to_string());
        let usage = provider.complete(&sample_req()).await.unwrap().usage;
        assert_eq!((usage.cache_write_tokens, usage.cache_read_tokens), (0, 0));
    }

    #[test]
    fn a_leading_system_message_or_too_many_breakpoints_are_refused_before_sending() {
        let (sys, user) = (Message::system("x"), Message::user("y"));
        assert!(matches!(
            wire_messages(&[&sys, &user]),
            Err(LlmError::Misconfig(_))
        ));
        let five: Vec<Message> = (0..5)
            .map(|i| Message::user(i.to_string()).cached())
            .collect();
        let five: Vec<&Message> = five.iter().collect();
        assert!(matches!(wire_messages(&five), Err(LlmError::Misconfig(_))));
        assert!(wire_messages(&five[..4]).is_ok());
    }

    /// A model without mid-conversation system messages answers 400; the
    /// call is retried with the instructions in the system prompt, and the
    /// model is remembered.
    #[tokio::test]
    async fn a_model_without_mid_conversation_system_messages_gets_them_folded() {
        let bodies: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let seen = bodies.clone();
        let app = Router::new().route(
            "/v1/messages",
            post(move |Json(body): Json<serde_json::Value>| {
                let seen = seen.clone();
                async move {
                    let mid_system = body["messages"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|m| m["role"] == "system");
                    seen.lock().unwrap().push(body);
                    if mid_system {
                        (
                            axum::http::StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({"type": "error", "error": {
                                "type": "invalid_request_error",
                                "message": "role 'system' is not supported on this model"}})),
                        )
                    } else {
                        (
                            axum::http::StatusCode::OK,
                            Json(serde_json::json!({
                                "content": [{"type": "text", "text": "ok"}],
                                "model": "claude-old",
                                "usage": {"input_tokens": 1, "output_tokens": 1}
                            })),
                        )
                    }
                }
            }),
        );
        let base = spawn_stub(app).await;
        let provider = AnthropicProvider::with_config(
            "k".to_string(),
            base,
            "claude-old".to_string(),
            "c".to_string(),
        );
        let req = CompletionRequest {
            system: "preamble".to_string(),
            messages: vec![
                Message::user("case file").cached(),
                Message::system("role instructions"),
            ],
            ..sample_req()
        };
        assert_eq!(provider.complete(&req).await.unwrap().text, "ok");
        assert_eq!(provider.complete(&req).await.unwrap().text, "ok");
        let b = bodies.lock().unwrap();
        // First call: refused; retried folded. Second call: folded at once.
        assert_eq!(b.len(), 3);
        assert_eq!(b[0]["messages"][1]["role"], "system");
        for folded in [&b[1], &b[2]] {
            assert_eq!(folded["system"], "preamble\n\nrole instructions");
            assert_eq!(folded["messages"].as_array().unwrap().len(), 1);
            assert_eq!(
                folded["messages"][0]["content"][0]["cache_control"]["type"],
                "ephemeral"
            );
        }
    }

    /// A refusal and an exhausted budget are both billed: the provider returns
    /// them with their usage, and the router names the error.
    #[tokio::test]
    async fn refusals_and_exhausted_budgets_come_back_with_their_usage() {
        let (base, _) = stub_replying(serde_json::json!({
            "content": [],
            "model": "claude-haiku-5-5",
            "stop_reason": "refusal",
            "stop_details": {"type": "refusal", "category": "cyber", "explanation": "x"},
            "usage": {"input_tokens": 900, "output_tokens": 3}
        }))
        .await;
        let provider =
            AnthropicProvider::with_config("k".to_string(), base, "f".to_string(), "c".to_string());
        let resp = provider.complete(&cheap_req()).await.unwrap();
        assert_eq!(
            resp.stop,
            StopReason::Refusal {
                category: Some("cyber".into())
            }
        );
        assert_eq!(resp.usage.input_tokens, 900);

        let (base, _) = stub_replying(serde_json::json!({
            "content": [{"type": "thinking", "thinking": "", "signature": "sig"}],
            "model": "claude-haiku-5-5",
            "stop_reason": "max_tokens",
            "usage": {"input_tokens": 900, "output_tokens": 700}
        }))
        .await;
        let provider =
            AnthropicProvider::with_config("k".to_string(), base, "f".to_string(), "c".to_string());
        let resp = provider.complete(&cheap_req()).await.unwrap();
        assert_eq!(resp.stop, StopReason::MaxTokens);
        assert!(resp.text.is_empty());
        assert_eq!(resp.usage.output_tokens, 700);
    }
}
