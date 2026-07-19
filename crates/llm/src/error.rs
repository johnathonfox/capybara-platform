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
    #[error("misconfigured: {0}")]
    Misconfig(String),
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
    fn throttled_and_empty_response_have_fixed_messages() {
        assert_eq!(LlmError::Throttled.to_string(), "throttled");
        assert_eq!(
            LlmError::EmptyResponse.to_string(),
            "empty response after processing"
        );
    }
}
