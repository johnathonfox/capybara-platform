//! `PipelineError` — the pipeline's transport/prompt/spec-shape failure
//! type. A deterministic promotion-gate `Fail` is NEVER one of these
//! variants; it rides inside a successfully-returned `Candidate` instead
//! (design doc: "a gate Fail is a valid outcome, not an error").

use contracts::spec::SpecError;
use llm::LlmError;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PipelineError {
    #[error("llm: {0}")]
    Llm(#[from] LlmError),
    #[error("missing prompt for role '{0}'")]
    MissingPrompt(String),
    #[error("architect spec failed strict parse: {0}")]
    InvalidSpec(#[from] SpecError),
    #[error("lenient parse failed: {0}")]
    LenientParse(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_prompt_display_carries_the_role_name() {
        let err = PipelineError::MissingPrompt("architect".to_string());
        assert_eq!(err.to_string(), "missing prompt for role 'architect'");
    }

    #[test]
    fn lenient_parse_display_carries_the_reason() {
        let err = PipelineError::LenientParse("missing field `thesis`".to_string());
        assert_eq!(
            err.to_string(),
            "lenient parse failed: missing field `thesis`"
        );
    }

    #[test]
    fn llm_error_converts_via_from() {
        let err: PipelineError = LlmError::Throttled.into();
        assert_eq!(err.to_string(), "llm: throttled");
    }

    #[test]
    fn spec_error_converts_via_from() {
        let spec_err = SpecError::Schema(vec!["missing spec_version".to_string()]);
        let err: PipelineError = spec_err.into();
        assert!(err
            .to_string()
            .starts_with("architect spec failed strict parse:"));
    }
}
