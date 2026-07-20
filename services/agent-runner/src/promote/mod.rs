//! Agent-runner -> registry integration (Phase 4 slice Q): run the
//! backtest, fold the gate, assemble the `PromotionReport`, and (when
//! armed via `AGENT_SUBMIT_ENABLED`) submit it to core-api's strategy
//! registry. `run_and_fold` (`backtest.rs`) is the single authoritative
//! source for the verdict — it recomputes geometry fresh from the spec
//! rather than trusting slice P's `Candidate.gate`. See
//! docs/superpowers/specs/2026-07-20-promotion-integration-design.md.

pub mod backtest;
pub mod client;

pub use backtest::run_and_fold;
pub use client::{HttpRegistryClient, Registered, RegistryClient, RegistryError, RemoteStatus};

#[derive(Debug, thiserror::Error)]
pub enum PromoteError {
    #[error("backtest: {0}")]
    Backtest(String),
    #[error("registry: {0}")]
    Registry(#[from] RegistryError),
}
