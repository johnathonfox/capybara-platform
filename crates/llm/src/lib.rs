//! `crates/llm` — Phase 4 slice N: the provider-abstracted LLM router. The
//! default is a deterministic `MockProvider` (no network, no spend); real
//! Anthropic/DeepSeek providers are wired but structurally gated off (see
//! `gate`). Only `services/agent-runner` may depend on this crate
//! (CLAUDE.md "Do not call any LLM from anywhere except agent-runner");
//! `tests/boundary.rs` enforces it in CI.

pub mod error;
pub mod gate;
pub mod mock;
pub mod provider;
pub mod types;

pub use error::LlmError;
pub use gate::ResolvedProvider;
pub use mock::MockProvider;
pub use provider::Provider;
pub use types::{CompletionRequest, CompletionResponse, Message, ModelId, Role, Tier, Usage};
