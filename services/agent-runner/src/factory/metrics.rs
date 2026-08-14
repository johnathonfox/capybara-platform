//! Telemetry (design doc Component 5): counters for cycle/brief throughput
//! plus a last-cycle gauge, through the Prometheus exporter `common::run`
//! already serves at `/metrics`. Mirrors
//! `services/core-api/src/oms/consume.rs`'s pattern: `describe_*!` once,
//! `counter!`/`gauge!` emit inline elsewhere. No histograms — none exist
//! anywhere in this repo.

use crate::factory::schedule::CycleStats;

pub fn describe() {
    metrics::describe_counter!(
        "factory_cycles_total",
        "Number of factory scheduler cycles run"
    );
    metrics::describe_counter!(
        "factory_briefs_total",
        "Number of scheduled briefs processed, labeled by outcome (pass|fail|error|skipped)"
    );
    metrics::describe_gauge!(
        "factory_last_cycle_briefs",
        "Number of briefs processed in the most recently completed cycle"
    );
}

pub fn record_cycle(stats: &CycleStats) {
    metrics::counter!("factory_cycles_total").increment(1);
    // Label values track the REGISTRY's outcome now. "pass"/"fail" were the
    // factory's own advisory verdict and read as approvals on cycles that
    // approved nothing, so the names changed with the meaning rather than
    // leaving a dashboard silently wrong.
    metrics::counter!("factory_briefs_total", "outcome" => "approved")
        .increment(stats.approved as u64);
    metrics::counter!("factory_briefs_total", "outcome" => "rejected")
        .increment(stats.rejected as u64);
    metrics::counter!("factory_briefs_total", "outcome" => "dry_run")
        .increment(stats.dry_run as u64);
    metrics::counter!("factory_briefs_total", "outcome" => "error").increment(stats.error as u64);
    metrics::counter!("factory_briefs_total", "outcome" => "skipped")
        .increment(stats.skipped as u64);
    let total = stats.approved + stats.rejected + stats.dry_run + stats.error + stats.skipped;
    metrics::gauge!("factory_last_cycle_briefs").set(total as f64);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Not an assertion on exported metric VALUES (this repo has no
    /// existing pattern for reading back the Prometheus registry in a unit
    /// test — callers assert on the returned `CycleStats` instead, see
    /// `schedule.rs`'s tests) — this just proves `describe`/`record_cycle`
    /// never panic for any `CycleStats` shape, including all-zero.
    #[test]
    fn describe_and_record_cycle_never_panic() {
        describe();
        record_cycle(&CycleStats::default());
        record_cycle(&CycleStats {
            approved: 2,
            rejected: 1,
            dry_run: 0,
            error: 1,
            skipped: 3,
        });
    }
}
