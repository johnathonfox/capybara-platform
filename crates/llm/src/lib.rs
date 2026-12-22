//! `crates/llm` — Phase 4 slice N: the provider-abstracted LLM router. The
//! default is a deterministic `MockProvider` (no network, no spend); real
//! Anthropic and OpenAI-compatible (DeepSeek, Kimi) providers are wired but
//! structurally gated off (see
//! `gate`). Only `services/agent-runner` may depend on this crate
//! (CLAUDE.md "Do not call any LLM from anywhere except agent-runner");
//! `tests/boundary.rs` enforces it in CI.

pub mod anthropic;
pub mod budget;
mod cost;
pub mod cot;
pub mod error;
pub mod fingerprint;
pub mod gate;
pub mod http;
pub mod mock;
pub mod openai_compat;
pub mod provider;
pub mod router;
pub mod sleeper;
pub mod types;

pub use anthropic::AnthropicProvider;
pub use budget::{BudgetConfig, BudgetedProvider, RunLedger};
pub use cost::compute_cost;
pub use error::LlmError;
pub use gate::{provider_from_env, provider_from_env_scoped, AnyProvider, ResolvedProvider};
pub use http::HttpTimeouts;
pub use mock::MockProvider;
pub use openai_compat::{OpenAiCompatProvider, Vendor};
pub use provider::Provider;
pub use router::{Router, RouterConfig, TierPrice};
pub use sleeper::{NoopSleeper, Sleeper, TokioSleeper};
pub use types::{
    CompletionRequest, CompletionResponse, Message, ModelId, Role, StopReason, Tier, Usage,
};
