//! The strategy factory: analyst/debate/architect/critic roles via the LLM
//! router. Prompts are hot-reloaded data files in prompts/. Phase 4.
//!
//! Slice N: only `router_boot` exists — building the router from env and
//! proving it answers a request. No agent jobs yet (slice P).

pub mod guardrail;
pub mod lenient;
pub mod prompts;
pub mod router_boot;
