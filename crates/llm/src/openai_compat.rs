//! One provider for every OpenAI-compatible chat-completions vendor.
//!
//! DeepSeek and Kimi (Moonshot) speak byte-identical wire format — bearer
//! auth, `POST {base}/chat/completions`, `{model, max_tokens, temperature,
//! messages}` in and `choices[].message.content` + `usage.{prompt,completion}
//! _tokens` out. This module is the former `deepseek.rs` generalised: the
//! vendor only selects a default base URL, default model ids, and an env
//! prefix. Adding another OpenAI-compatible vendor is a `Vendor` variant, not
//! a new HTTP client.
//!
//! **Reasoning models.** Both vendors' frontier models (`deepseek-v4-pro`,
//! `kimi-k3` — the latter thinks unconditionally) return chain-of-thought in
//! a SEPARATE `reasoning_content` field alongside the real answer in
//! `content`. We read `content` only, so the CoT is dropped at the boundary
//! by construction. The case worth naming is `content` empty while
//! `reasoning_content` is populated: that is a real vendor behaviour (it took
//! down the 2026-08-19 DeepSeek attempt as a bare "empty response after
//! processing") and it gets its own error so the next operator sees the cause
//! rather than a generic emptiness.
//!
//! Same posture as `AnthropicProvider`: no `#[derive(Debug)]`, key never in
//! an `LlmError`.

use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};

use crate::error::LlmError;
use crate::http::HttpTimeouts;
use crate::provider::Provider;
use crate::types::{role_str, CompletionRequest, CompletionResponse, ModelId, Tier, Usage};

/// An OpenAI-compatible vendor. Carries only defaults and an env prefix —
/// never behaviour, because the wire format is the same for all of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vendor {
    DeepSeek,
    Kimi,
}

impl Vendor {
    /// The `LLM_PROVIDER` token that selects this vendor.
    pub fn token(&self) -> &'static str {
        match self {
            Vendor::DeepSeek => "deepseek",
            Vendor::Kimi => "kimi",
        }
    }

    /// Env-var prefix. Every knob is `{PREFIX}_API_KEY`,
    /// `{PREFIX}_API_BASE_URL`, `{PREFIX}_MODEL_FRONTIER`,
    /// `{PREFIX}_MODEL_CHEAP`.
    pub fn env_prefix(&self) -> &'static str {
        match self {
            Vendor::DeepSeek => "DEEPSEEK",
            // MOONSHOT, not KIMI: the vendor is Moonshot AI, the host is
            // api.moonshot.ai, and their docs call the credential
            // MOONSHOT_API_KEY. An earlier revision of this used KIMI_* for
            // prefix consistency with the model names; the very first operator
            // to supply a key wrote MOONSHOT_API_KEY without hesitating, and
            // the mismatch cost a false "invalid key" diagnosis. Follow the
            // vendor.
            Vendor::Kimi => "MOONSHOT",
        }
    }

    /// Some vendors reject the sampling knobs the pipeline asks for.
    ///
    /// Kimi returns `400 invalid temperature: only 1 is allowed for this
    /// model` for ANY other value, and every pipeline stage requests
    /// `Decimal::ZERO` deliberately — so without this override Kimi fails
    /// 100% of calls. Measured 2026-09-09 on both `kimi-k3` and `kimi-k2.6`.
    ///
    /// CONSEQUENCE, stated because it is easy to miss: on Kimi the platform
    /// does NOT get the low-temperature stability it asks for everywhere
    /// else. Kimi output for an identical prompt varies more than
    /// DeepSeek's or Anthropic's. That is a property of the vendor, not a
    /// bug here, and it is a real consideration when ranking failover order.
    fn temperature_override(&self) -> Option<f64> {
        match self {
            Vendor::DeepSeek => None,
            Vendor::Kimi => Some(1.0),
        }
    }

    /// VENDOR-CONTROLLED NAMES, and they drift. `deepseek-v4-reasoner` /
    /// `deepseek-v4-chat` were correct when first written and were rejected
    /// on 2026-08-19 with "the supported API model names are deepseek-v4-pro
    /// or deepseek-v4-flash". A stale default is a 400 on every call — loud,
    /// but only once the vendor is actually selected, so defaults can rot
    /// unnoticed between uses. Both DeepSeek ids below were re-confirmed
    /// answering 200 on 2026-09-09; the Kimi ids come from
    /// platform.kimi.ai/docs/api/chat on the same day.
    fn defaults(&self) -> VendorDefaults {
        match self {
            Vendor::DeepSeek => VendorDefaults {
                base_url: "https://api.deepseek.com",
                frontier: "deepseek-v4-pro",
                cheap: "deepseek-v4-flash",
            },
            // Moonshot's own docs call the credential MOONSHOT_API_KEY; this
            // repo reads it from KIMI_API_KEY so every knob for the vendor
            // shares one prefix. Same secret, different variable name.
            Vendor::Kimi => VendorDefaults {
                base_url: "https://api.moonshot.ai/v1",
                frontier: "kimi-k3",
                cheap: "kimi-k2.6",
            },
        }
    }
}

struct VendorDefaults {
    base_url: &'static str,
    frontier: &'static str,
    cheap: &'static str,
}

pub struct OpenAiCompatProvider {
    http: reqwest::Client,
    vendor: Vendor,
    api_key: String,
    base_url: String,
    model_frontier: String,
    model_cheap: String,
}

impl OpenAiCompatProvider {
    /// Builds from env for `vendor`. `api_key` is supplied by the gate, which
    /// already read `{PREFIX}_API_KEY` — this never reads the key itself.
    pub fn from_env(vendor: Vendor, api_key: String) -> Self {
        Self::from_reads(vendor, api_key, |k| std::env::var(k).ok())
    }

    /// [`Self::from_env`] over any reader. The gate hands a scoped consumer a
    /// scoped reader, so `IDEA_DEEPSEEK_MODEL_CHEAP` is read before
    /// `DEEPSEEK_MODEL_CHEAP` (BACKLOG `SB-3`).
    pub fn from_reads(
        vendor: Vendor,
        api_key: String,
        read: impl Fn(&str) -> Option<String>,
    ) -> Self {
        let d = vendor.defaults();
        let p = vendor.env_prefix();
        let or = |k: String, default: &str| read(&k).unwrap_or_else(|| default.to_string());
        Self::with_config(
            vendor,
            api_key,
            or(format!("{p}_API_BASE_URL"), d.base_url),
            or(format!("{p}_MODEL_FRONTIER"), d.frontier),
            or(format!("{p}_MODEL_CHEAP"), d.cheap),
        )
    }

    /// Explicit-config constructor — points at a local stub server in tests.
    pub fn with_config(
        vendor: Vendor,
        api_key: String,
        base_url: String,
        model_frontier: String,
        model_cheap: String,
    ) -> Self {
        Self {
            http: HttpTimeouts::from_env().client(),
            vendor,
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

    pub fn vendor(&self) -> Vendor {
        self.vendor
    }

    /// The model id a tier resolves to.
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
    content: &'a str,
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    max_tokens: u32,
    temperature: f64,
    messages: Vec<WireMessage<'a>>,
}

#[derive(Deserialize)]
struct ChoiceMessage {
    #[serde(default)]
    content: String,
    /// Present on reasoning models (`deepseek-v4-pro`, `kimi-k3`). Read only
    /// to diagnose an empty `content` — never surfaced to a caller, so no
    /// chain-of-thought can reach an agent through this provider.
    #[serde(default)]
    reasoning_content: Option<String>,
}

#[derive(Deserialize)]
struct Choice {
    message: ChoiceMessage,
}

#[derive(Deserialize)]
struct ChatUsage {
    prompt_tokens: u32,
    completion_tokens: u32,
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<Choice>,
    model: String,
    usage: ChatUsage,
}

impl Provider for OpenAiCompatProvider {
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

        let body = ChatRequest {
            model: self.model_for(req.tier),
            max_tokens: req.max_tokens,
            temperature: self
                .vendor
                .temperature_override()
                .unwrap_or_else(|| req.temperature.to_f64().unwrap_or(1.0)),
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

        let parsed: ChatResponse =
            serde_json::from_str(&text).map_err(|e| LlmError::Parse(e.to_string()))?;
        let Some(choice) = parsed.choices.into_iter().next() else {
            return Err(LlmError::EmptyResponse);
        };

        if choice.message.content.trim().is_empty() {
            // Name the reasoning-only shape rather than folding it into
            // `EmptyResponse`: they need different fixes (raise max_tokens /
            // switch tier, versus the vendor genuinely returned nothing).
            if let Some(r) = choice.message.reasoning_content.as_deref() {
                if !r.trim().is_empty() {
                    return Err(LlmError::ReasoningOnly {
                        vendor: self.vendor.token(),
                        reasoning_chars: r.chars().count(),
                    });
                }
            }
            return Err(LlmError::EmptyResponse);
        }

        Ok(CompletionResponse {
            stop: crate::types::StopReason::Complete,
            text: choice.message.content,
            model: ModelId(parsed.model),
            usage: Usage {
                input_tokens: parsed.usage.prompt_tokens,
                output_tokens: parsed.usage.completion_tokens,
                ..Default::default()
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
                cache: false,
                role: Role::User,
                content: "analyze BTC".to_string(),
            }],
            max_tokens: 256,
            temperature: Decimal::ZERO,
            label: "analyst".to_string(),
        }
    }

    fn provider_at(base: String) -> OpenAiCompatProvider {
        OpenAiCompatProvider::with_config(
            Vendor::DeepSeek,
            "k".to_string(),
            base,
            "m".to_string(),
            "m2".to_string(),
        )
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
                            "model": "deepseek-v4-flash",
                            "usage": {"prompt_tokens": 8, "completion_tokens": 4}
                        }))
                    }
                },
            ),
        );
        let base = spawn_stub(app).await;
        let provider = OpenAiCompatProvider::with_config(
            Vendor::DeepSeek,
            "ds-test-key".to_string(),
            base,
            "deepseek-v4-pro".to_string(),
            "deepseek-v4-flash".to_string(),
        );

        let resp = provider.complete(&sample_req()).await.unwrap();

        assert_eq!(resp.text, "hello from deepseek");
        assert_eq!(resp.model, ModelId("deepseek-v4-flash".to_string()));
        assert_eq!(resp.usage.input_tokens, 8);
        assert_eq!(resp.usage.output_tokens, 4);

        let (auth, body) = captured.lock().unwrap().take().unwrap();
        assert_eq!(auth, "Bearer ds-test-key");
        assert_eq!(body["model"], "deepseek-v4-flash");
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
        let err = provider_at(base).complete(&sample_req()).await.unwrap_err();
        assert!(matches!(err, LlmError::Throttled));
    }

    #[tokio::test]
    async fn complete_treats_an_empty_choices_array_as_empty_response() {
        let app = Router::new().route(
            "/chat/completions",
            post(|| async {
                Json(serde_json::json!({
                    "choices": [],
                    "model": "deepseek-v4-flash",
                    "usage": {"prompt_tokens": 1, "completion_tokens": 0}
                }))
            }),
        );
        let base = spawn_stub(app).await;
        let err = provider_at(base).complete(&sample_req()).await.unwrap_err();
        assert!(matches!(err, LlmError::EmptyResponse));
    }

    /// The 2026-08-19 `deepseek-v4-pro` failure, pinned. A reasoning model
    /// that spends its whole budget thinking returns an empty `content` beside
    /// a populated `reasoning_content`; that must be diagnosable, not a bare
    /// "empty response after processing".
    #[tokio::test]
    async fn reasoning_only_response_is_named_not_folded_into_empty_response() {
        let app = Router::new().route(
            "/chat/completions",
            post(|| async {
                Json(serde_json::json!({
                    "choices": [{"message": {
                        "content": "",
                        "reasoning_content": "let me think about this at length"
                    }}],
                    "model": "deepseek-v4-pro",
                    "usage": {"prompt_tokens": 10, "completion_tokens": 400}
                }))
            }),
        );
        let base = spawn_stub(app).await;
        let err = provider_at(base).complete(&sample_req()).await.unwrap_err();
        match err {
            LlmError::ReasoningOnly {
                vendor,
                reasoning_chars,
            } => {
                assert_eq!(vendor, "deepseek");
                assert_eq!(reasoning_chars, 33);
            }
            other => panic!("expected ReasoningOnly, got {other:?}"),
        }
    }

    /// Chain-of-thought must never reach a caller: when BOTH fields are
    /// populated we return `content` and drop `reasoning_content` entirely.
    #[tokio::test]
    async fn reasoning_content_is_dropped_when_content_is_present() {
        let app = Router::new().route(
            "/chat/completions",
            post(|| async {
                Json(serde_json::json!({
                    "choices": [{"message": {
                        "content": "{\"verdict\":\"Pass\"}",
                        "reasoning_content": "SECRET-COT-MUST-NOT-LEAK"
                    }}],
                    "model": "kimi-k3",
                    "usage": {"prompt_tokens": 5, "completion_tokens": 6}
                }))
            }),
        );
        let base = spawn_stub(app).await;
        let resp = provider_at(base).complete(&sample_req()).await.unwrap();
        assert_eq!(resp.text, "{\"verdict\":\"Pass\"}");
        assert!(!resp.text.contains("SECRET-COT-MUST-NOT-LEAK"));
    }

    /// A whitespace-only `content` is as empty as `""` — otherwise the router
    /// would meter cost on a response the pipeline cannot parse.
    #[tokio::test]
    async fn whitespace_only_content_counts_as_empty() {
        let app = Router::new().route(
            "/chat/completions",
            post(|| async {
                Json(serde_json::json!({
                    "choices": [{"message": {"content": "   \n  "}}],
                    "model": "deepseek-v4-flash",
                    "usage": {"prompt_tokens": 1, "completion_tokens": 1}
                }))
            }),
        );
        let base = spawn_stub(app).await;
        let err = provider_at(base).complete(&sample_req()).await.unwrap_err();
        assert!(matches!(err, LlmError::EmptyResponse));
    }

    #[test]
    fn vendor_tokens_and_prefixes_are_distinct_and_stable() {
        assert_eq!(Vendor::DeepSeek.token(), "deepseek");
        assert_eq!(Vendor::Kimi.token(), "kimi");
        assert_eq!(Vendor::DeepSeek.env_prefix(), "DEEPSEEK");
        // Follows the vendor's own naming, NOT the model-name prefix — see
        // `env_prefix`. Pinned because "fixing" it to KIMI would silently
        // stop reading an operator's existing MOONSHOT_API_KEY and present
        // as an authentication failure.
        assert_eq!(Vendor::Kimi.env_prefix(), "MOONSHOT");
    }

    /// Kimi 400s on any temperature but 1, and every pipeline stage asks for
    /// zero. Without the override that is a 100% failure rate, so this pins
    /// BOTH halves: Kimi is forced to 1, and DeepSeek still honours what the
    /// caller asked for.
    #[tokio::test]
    async fn kimi_forces_temperature_to_one_and_deepseek_does_not() {
        use std::sync::{Arc, Mutex};
        let seen: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        let app = Router::new().route(
            "/chat/completions",
            post(move |Json(body): Json<serde_json::Value>| {
                let seen = seen2.clone();
                async move {
                    seen.lock().unwrap().push(body);
                    Json(serde_json::json!({
                        "choices": [{"message": {"content": "ok"}}],
                        "model": "m",
                        "usage": {"prompt_tokens": 1, "completion_tokens": 1}
                    }))
                }
            }),
        );
        let base = spawn_stub(app).await;

        for vendor in [Vendor::Kimi, Vendor::DeepSeek] {
            let p = OpenAiCompatProvider::with_config(
                vendor,
                "k".to_string(),
                base.clone(),
                "m".to_string(),
                "m2".to_string(),
            );
            // The pipeline's real value: every stage requests exactly this.
            let mut req = sample_req();
            req.temperature = Decimal::ZERO;
            p.complete(&req).await.unwrap();
        }

        let bodies = seen.lock().unwrap();
        assert_eq!(bodies[0]["temperature"], 1.0, "kimi must be forced to 1");
        assert_eq!(
            bodies[1]["temperature"], 0.0,
            "deepseek must keep the caller's temperature"
        );
    }

    /// Kimi's base URL carries the `/v1` that DeepSeek's does not, and the
    /// request path is appended to it — so this pins the full URL shape, which
    /// is the single easiest thing to get wrong when adding a vendor.
    #[test]
    fn kimi_defaults_match_the_published_moonshot_endpoint() {
        let d = Vendor::Kimi.defaults();
        assert_eq!(d.base_url, "https://api.moonshot.ai/v1");
        assert_eq!(
            format!("{}/chat/completions", d.base_url.trim_end_matches('/')),
            "https://api.moonshot.ai/v1/chat/completions"
        );
        assert_eq!(d.frontier, "kimi-k3");
        assert_eq!(d.cheap, "kimi-k2.6");
    }

    #[test]
    fn deepseek_defaults_are_the_v4_ids_confirmed_live() {
        let d = Vendor::DeepSeek.defaults();
        assert_eq!(d.base_url, "https://api.deepseek.com");
        assert_eq!(d.frontier, "deepseek-v4-pro");
        assert_eq!(d.cheap, "deepseek-v4-flash");
    }

    /// #102: a vendor that accepts the connection and never answers must fail
    /// the call, not hang the factory. The outer 5s guard is only there so a
    /// regression FAILS instead of hanging the test run.
    #[tokio::test]
    async fn a_stalled_vendor_times_out_instead_of_hanging() {
        let base = crate::http::testing::spawn_silent_server().await;
        let provider = provider_at(base).with_timeouts(HttpTimeouts {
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
