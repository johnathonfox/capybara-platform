//! Phase 4 slice R — the LAST slice of Phase 4: the factory scheduler. Runs
//! `factory::run_one_brief` (Component 1) on a schedule, fetching bars from
//! Timescale (Component 2, `bars.rs`) instead of an NDJSON file, over an
//! operator-authored list of briefs (Component 4, `factory_schedule.yaml` /
//! `brief_schedule.rs`), emitting telemetry (Component 5, `metrics.rs`).
//! Gated OFF by default (`FACTORY_SCHEDULE_ENABLED`); even armed, the
//! registry WRITE stays independently gated by `AGENT_SUBMIT_ENABLED` (the
//! same gate slice Q already enforces) and the LLM stays mocked
//! (`LLM_LIVE_ENABLED`). See
//! docs/superpowers/specs/2026-07-20-factory-scheduler-design.md.

pub mod bars;
pub mod brief_schedule;
pub mod due;
pub mod health;
pub mod metrics;
pub mod run_once;
pub mod schedule;

pub use brief_schedule::{FactorySchedule, ScheduledBrief};
pub use health::{FactoryHealth, FactoryHealthStatus};
pub use run_once::run_one_brief;
pub use schedule::{
    run, run_cycle, run_cycle_with_bars, CycleStats, FactoryDeps, FactoryScheduleConfig,
};

/// Every error `factory::` code can produce. Per-brief errors are caught
/// inside `schedule::run_cycle`/`run_cycle_with_bars` (logged + counted)
/// and never propagate out of a cycle.
#[derive(Debug, thiserror::Error)]
pub enum FactoryError {
    #[error("pipeline: {0}")]
    Pipeline(#[from] crate::pipeline::error::PipelineError),
    #[error("promote: {0}")]
    Promote(#[from] crate::promote::PromoteError),
    #[error("bars: {0}")]
    Bars(String),
    #[error("schedule: {0}")]
    Schedule(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipeline_error_converts_via_from() {
        let err: FactoryError =
            crate::pipeline::error::PipelineError::MissingPrompt("architect".to_string()).into();
        assert_eq!(
            err.to_string(),
            "pipeline: missing prompt for role 'architect'"
        );
    }

    #[test]
    fn bars_and_schedule_variants_display_their_message() {
        assert_eq!(
            FactoryError::Bars("connection refused".to_string()).to_string(),
            "bars: connection refused"
        );
        assert_eq!(
            FactoryError::Schedule("missing briefs key".to_string()).to_string(),
            "schedule: missing briefs key"
        );
    }
}
