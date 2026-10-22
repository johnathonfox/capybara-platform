//! Request/response types shared by every `Provider` (mock and real). `Tier`
//! (ADR-14: frontier for architect/debate, cheap for analyst bulk) drives
//! both the per-provider model-id lookup (each `Provider` impl owns its own
//! tier→model mapping — see `anthropic.rs`/`deepseek.rs`) and the router's
//! per-tier token floor / price (`router.rs`). Money is `Decimal`, never
//! `f64` (CLAUDE.md principle #4); token counts are plain integers.

use rust_decimal::Decimal;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tier {
    Frontier,
    Cheap,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ModelId(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    System,
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub role: Role,
    pub content: String,
    /// A prompt-cache breakpoint after this message: the request up to here
    /// is written to (or read from) the provider's cache. Only Anthropic
    /// acts on it (`cache_control`); other providers ignore it.
    pub cache: bool,
}

impl Message {
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: content.into(),
            cache: false,
        }
    }

    /// An operator instruction placed among the messages, after the user
    /// content it refers to (Anthropic: a mid-conversation system message).
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            content: content.into(),
            cache: false,
        }
    }

    /// The same message with a cache breakpoint after it.
    pub fn cached(self) -> Self {
        Self {
            cache: true,
            ..self
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompletionRequest {
    pub tier: Tier,
    pub system: String,
    pub messages: Vec<Message>,
    pub max_tokens: u32,
    pub temperature: Decimal,
    /// Caller tag (strategy id / agent role) — cost metering is tagged by
    /// this, never by anything that could contain a secret.
    pub label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Usage {
    /// Input billed at the full price: with prompt caching, only what came
    /// after the last cache hit or write.
    pub input_tokens: u32,
    pub output_tokens: u32,
    /// Input written to the prompt cache (billed above the input price).
    pub cache_write_tokens: u32,
    /// Input read from the prompt cache (billed far below it).
    pub cache_read_tokens: u32,
}

impl Usage {
    /// Every input token the model read, cached or not.
    pub fn total_input(&self) -> u32 {
        self.input_tokens
            .saturating_add(self.cache_write_tokens)
            .saturating_add(self.cache_read_tokens)
    }
}

/// Why the model stopped. Providers that do not report it say `Complete`.
/// The router turns `Refusal`, and `MaxTokens` with no text, into named
/// errors after the call is metered, so billed tokens are always counted.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum StopReason {
    /// Ended on its own (or the provider does not say).
    #[default]
    Complete,
    /// Hit `max_tokens`. With adaptive thinking the budget can be spent before
    /// any text, so the text may be empty or cut short.
    MaxTokens,
    /// A safety classifier declined the request (HTTP 200). `category` is the
    /// vendor's label, never prompt text.
    Refusal { category: Option<String> },
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompletionResponse {
    pub text: String,
    pub model: ModelId,
    pub usage: Usage,
    pub stop: StopReason,
}

/// Wire-role string shared by both real providers (Anthropic and DeepSeek
/// both use `"system"|"user"|"assistant"`) — kept here once (DRY) rather
/// than duplicated in `anthropic.rs`/`deepseek.rs`.
pub fn role_str(role: Role) -> &'static str {
    match role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_request_holds_a_decimal_temperature_not_a_float() {
        let req = CompletionRequest {
            tier: Tier::Frontier,
            system: "you are a strategy analyst".to_string(),
            messages: vec![Message {
                cache: false,
                role: Role::User,
                content: "analyze AAPL".to_string(),
            }],
            max_tokens: 512,
            temperature: Decimal::new(2, 1), // 0.2
            label: "analyst".to_string(),
        };
        assert_eq!(req.temperature, Decimal::new(2, 1));
        assert_eq!(req.messages[0].content, "analyze AAPL");
    }

    #[test]
    fn role_str_matches_the_openai_and_anthropic_wire_convention() {
        assert_eq!(role_str(Role::System), "system");
        assert_eq!(role_str(Role::User), "user");
        assert_eq!(role_str(Role::Assistant), "assistant");
    }

    #[test]
    fn completion_response_is_cloneable_and_comparable() {
        let a = CompletionResponse {
            stop: StopReason::Complete,
            text: "hi".to_string(),
            model: ModelId("mock-cheap".to_string()),
            usage: Usage {
                input_tokens: 3,
                output_tokens: 1,
                ..Default::default()
            },
        };
        let b = a.clone();
        assert_eq!(a, b);
    }
}
