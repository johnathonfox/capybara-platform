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
//! transcript.
//! Slice Q: `promote` — backtest + fold + (gated) registry submit.
//! Slice R (THE LAST slice of Phase 4): `factory` — runs `promote`'s chain
//! (via `factory::run_one_brief`) on a schedule, over real Timescale bars,
//! gated OFF by default (`FACTORY_SCHEDULE_ENABLED`).
//! B6: `ideas` — the trade-idea committee and its worker (DECISIONS 21),
//! gated OFF by default (`IDEA_WORKER_ENABLED`).
//! `levels` — the ticket's "Ask the analyst" worker (DECISIONS 24), gated OFF
//! by default (`LEVELS_WORKER_ENABLED`).
//! `watch` — the index watch's news triage worker (DECISIONS 44), gated OFF
//! by default (`TRIAGE_WORKER_ENABLED`).

pub mod briefs;
pub mod factory;
pub mod guardrail;
pub mod ideas;
pub mod lenient;
pub mod levels;
pub mod pipeline;
pub mod promote;
pub mod prompts;
pub mod router_boot;
pub mod run_record;
pub mod watch;
