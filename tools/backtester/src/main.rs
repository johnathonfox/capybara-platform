//! CLI over spec-engine, driven over historical bars. Same interpreter as
//! live — that is the point. Phase 3, Slice J.

mod bars;
mod engine;
mod fills;
mod metrics;
mod portfolio;
mod report;
mod timeframe;

fn main() {
    println!(
        "backtester: scaffold — see PLAN.md / docs/superpowers/plans/2026-07-17-backtester.md"
    );
}
