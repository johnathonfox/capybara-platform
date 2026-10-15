//! Strategy briefs (DECISIONS 22): storage, lifecycle and routes for the
//! operator's request to author a strategy.
//!
//! Who does what:
//! - **The operator** (admin session) writes a brief: a registry instrument,
//!   an objective, long-only or not. core-api fixes its lineage id and queues
//!   it, within per-day and open-brief limits.
//! - **agent-runner's brief worker** (service token) claims it, runs the
//!   factory pipeline behind its own per-run spend cap, registers the spec
//!   and submits its promotion like the scheduled factory does, then reports
//!   the run's cost and the version it registered.
//! - **core-api** decides: its promotion gate recomputes and backtests the
//!   spec, and a brief shows core-api's own record for that version, never
//!   the worker's claim. Activation stays a separate admin step; nothing here
//!   touches the order path.
pub mod config;
pub mod db;
pub mod http;
pub mod shortable;
pub mod state;
pub mod status;
pub mod sweep;

pub use config::BriefsConfig;
pub use http::{router, BriefsState};
pub use shortable::Shortability;
