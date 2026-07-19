//! The `Provider` trait every LLM backend implements (mock and real).
//!
//! Internal trait: it never crosses a crate boundary as a `dyn Provider`
//! object — `#[allow(async_fn_in_trait)]` traits are not `dyn`-compatible on
//! this toolchain (async fn in trait has no vtable-safe desugaring without
//! boxing every call). Callers that need runtime polymorphism across the
//! three concrete providers use the `AnyProvider` enum (`gate.rs`) instead;
//! `Router` is generic over `P: Provider`. Same posture as bot-runtime's
//! `CoreApiClient` (see `services/bot-runtime/src/core_api_client.rs`).
#[allow(async_fn_in_trait)]
pub trait Provider {
    async fn complete(
        &self,
        req: &crate::types::CompletionRequest,
    ) -> Result<crate::types::CompletionResponse, crate::error::LlmError>;
}
