//! One model call as a run's transcript stores it: shared by the idea
//! committee (`idea_runs.transcript`) and the brief worker
//! (`strategy_brief_runs.transcript`). Output text only, cut to
//! [`TRANSCRIPT_CHARS`]; never a prompt, a key or a URL.

/// Longest role output kept in a transcript, in chars.
pub const TRANSCRIPT_CHARS: usize = 4000;

/// One step of a run as stored in its transcript and shown on its page.
/// Fields after `output` were added 2026-10-04 and are absent from older
/// runs; readers treat every one as optional.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Turn {
    pub role: String,
    pub tier: &'static str,
    pub output: String,
    /// The model that answered (not recorded for the guardrail paraphrase).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens_in: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens_out: Option<u32>,
    /// Of `tokens_in`, those written to and read from the prompt cache.
    /// Absent when the call used no cache (added 2026-10-22, F-44).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u32>,
    /// Wall time of the call, pacing and retries included.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
    /// `output` was cut to `TRANSCRIPT_CHARS`.
    pub truncated: bool,
    /// The model stopped at its token limit (adaptive thinking can spend
    /// most of it), so the analysis may be cut short. Added 2026-10-08.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cut_at_token_limit: bool,
}

impl Turn {
    pub fn new(role: &str, tier: &'static str, text: &str) -> Self {
        Self {
            role: role.to_string(),
            tier,
            output: text.chars().take(TRANSCRIPT_CHARS).collect(),
            model: None,
            tokens_in: None,
            tokens_out: None,
            cache_write_tokens: None,
            cache_read_tokens: None,
            elapsed_ms: None,
            truncated: text.chars().count() > TRANSCRIPT_CHARS,
            cut_at_token_limit: false,
        }
    }
}
