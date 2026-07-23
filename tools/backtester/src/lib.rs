//! Library surface for the backtester: `run_backtest` drives the exact same
//! spec-engine pipeline `main.rs`'s CLI wraps — Slice M's small lift so
//! `tools/promote` (and any future gate) can call the backtester directly,
//! deterministically, with no subprocess. No behavior change: every module
//! below is byte-for-byte the same as before the lift; only visibility
//! (`mod` -> `pub mod`) changed, and the `main.rs`-private orchestration
//! functions moved into `run.rs`.

pub mod bars;
pub mod engine;
pub mod fills;
pub mod metrics;
pub mod portfolio;
pub mod report;
mod run;
pub mod timescale_bars;

pub use run::{resolve_single_symbol, run_backtest, run_inputs, BacktestConfig, RunInputs};
