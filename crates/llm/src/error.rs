//! `LlmError` — deliberately holds no API-key field anywhere, so there is no
//! way for a key to leak through a `{}`/`{:?}` of this type (CLAUDE.md: keys
//! are never logged/printed).

use thiserror::Error;

#[derive(Debug, Error)]
pub enum LlmError {
    #[error("http: {0}")]
    Http(#[from] reqwest::Error),
    #[error("provider returned {0}: {1}")]
    Status(u16, String),
    #[error("throttled")]
    Throttled,
    #[error("parse: {0}")]
    Parse(String),
    #[error("empty response after processing")]
    EmptyResponse,
    /// A reasoning model spent its whole budget in `reasoning_content` and
    /// returned an empty `content`. Distinct from `EmptyResponse` because the
    /// fix is different (raise `max_tokens`, or use the cheap tier), and
    /// because an unnamed version of this took down the 2026-08-19 DeepSeek
    /// attempt. Carries no key and no CoT text — only its length.
    #[error(
        "{vendor} returned only reasoning_content ({reasoning_chars} chars); content was empty"
    )]
    ReasoningOnly {
        vendor: &'static str,
        reasoning_chars: usize,
    },
    /// The model declined the request (Anthropic `stop_reason: "refusal"`).
    /// The same input is declined again, so it is not worth a retry. Carries
    /// the vendor's category only, never prompt text.
    #[error("model refused ({})", category.as_deref().unwrap_or("no category"))]
    Refused { category: Option<String> },
    /// The model stopped at `max_tokens` before writing any text: adaptive
    /// thinking spent the budget. The fix is a higher `max_tokens` or floor.
    #[error("max_tokens ({max_tokens}) spent before any text")]
    TokensExhausted { max_tokens: u32 },
    #[error("misconfigured: {0}")]
    Misconfig(String),
    /// Refused BEFORE the call: its worst-case cost would take the run past
    /// its cap (`budget::BudgetedProvider`). Nothing was sent or spent.
    #[error("budget exceeded: spent {spent}, this call could cost up to {worst_case}, cap {cap}")]
    BudgetExceeded {
        spent: rust_decimal::Decimal,
        worst_case: rust_decimal::Decimal,
        cap: rust_decimal::Decimal,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_display_carries_the_code_and_body() {
        let e = LlmError::Status(502, "vendor down".to_string());
        assert_eq!(e.to_string(), "provider returned 502: vendor down");
    }

    #[test]
    fn misconfig_display_carries_the_reason() {
        let e = LlmError::Misconfig(
            "LLM_PROVIDER=anthropic requires LLM_LIVE_ENABLED=true".to_string(),
        );
        assert_eq!(
            e.to_string(),
            "misconfigured: LLM_PROVIDER=anthropic requires LLM_LIVE_ENABLED=true"
        );
    }

    #[test]
    fn refusal_and_exhausted_tokens_name_their_cause() {
        assert_eq!(
            LlmError::Refused {
                category: Some("cyber".into())
            }
            .to_string(),
            "model refused (cyber)"
        );
        assert_eq!(
            LlmError::Refused { category: None }.to_string(),
            "model refused (no category)"
        );
        assert_eq!(
            LlmError::TokensExhausted { max_tokens: 700 }.to_string(),
            "max_tokens (700) spent before any text"
        );
    }

    #[test]
    fn throttled_and_empty_response_have_fixed_messages() {
        assert_eq!(LlmError::Throttled.to_string(), "throttled");
        assert_eq!(
            LlmError::EmptyResponse.to_string(),
            "empty response after processing"
        );
    }
}

#[cfg(test)]
mod reasoning_only_tests {
    use super::*;

    #[test]
    fn reasoning_only_names_the_vendor_and_length_but_no_content() {
        let e = LlmError::ReasoningOnly {
            vendor: "kimi",
            reasoning_chars: 1312,
        };
        assert_eq!(
            e.to_string(),
            "kimi returned only reasoning_content (1312 chars); content was empty"
        );
    }
}
