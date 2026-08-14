//! Phase 4 slice P: the four-stage LLM pipeline (analyst -> debate ->
//! architect -> risk-critic) plus the inline deterministic promotion gate.
//! See docs/superpowers/specs/2026-07-20-agent-pipeline-design.md.

pub mod brief;
pub mod error;
pub mod lineage;
pub mod roles;
pub mod run;
pub mod stages;
pub mod transcript;

pub use brief::{ExternalSnippet, SourceLabel, StrategyBrief};
pub use error::PipelineError;
pub use run::{run_pipeline, Candidate, PipelineConfig};
pub use transcript::{Transcript, TranscriptEntry};
