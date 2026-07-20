//! The strategy factory: analyst/debate/architect/critic roles via the LLM
//! router. Prompts are hot-reloaded data files in prompts/ (`prompts`
//! module). Untrusted external text (news/social) reaches a model ONLY via
//! `guardrail::neutralize` — length-cap + strip-control + paraphrase-
//! through-the-router with an untrusted-data framing; never spliced
//! directly into a prompt. Intermediate agent JSON uses
//! `lenient::parse_lenient` (unknown keys ignored); the final strategy spec
//! stays strict via `contracts::spec::parse_any` (ADR-15). Phase 4.
//!
//! Slice N: `router_boot` builds the router from env (mock by default).
//! Slice O: `prompts`, `guardrail`, `lenient` — the building blocks above.
//! Slice P: `pipeline` — the multi-agent factory. `pipeline::run_pipeline`
//! runs analyst → debate → architect → risk-critic against the router, then
//! hands the proposed spec to the deterministic promotion gate
//! (`promotion::check` — recompute-from-geometry, `stated ≠ recomputed`) for
//! the verdict: LLMs propose, the deterministic gate decides. The result is
//! a `pipeline::Candidate` carrying the spec, claims, `GateReport`, and
//! transcript. No scheduling / registry submission yet (slices Q/R).

pub mod guardrail;
pub mod lenient;
pub mod pipeline;
pub mod promote;
pub mod prompts;
pub mod router_boot;
