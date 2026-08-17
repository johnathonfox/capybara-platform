//! Config loading, telemetry, and the standard service runtime shared by every
//! deployable. Booting a service gives you JSON tracing, a Prometheus
//! `/metrics` endpoint, and an SNTP clock-drift monitor surfaced in `/healthz`
//! — a skewed clock corrupts trading decisions silently, so drift is a
//! first-class health signal (CLAUDE.md; PLAN.md phase 0).

pub mod clock;
pub mod config;
pub mod ct;
pub mod deferred;
pub mod digest;
pub mod prom;
pub mod rate;
pub mod server;
pub mod session;
pub mod shutdown;
pub mod startup;
pub mod telemetry;
pub mod time;

pub use server::{exit_on_shutdown_signal, health_router, run, run_service};
