//! Executes a registry-approved strategy spec live on paper via the shared
//! `spec_engine::StrategyEngine` — the interpreter is never forked (principle
//! #8). Orders reach the broker ONLY through core-api's one order path
//! (principle #2); this crate makes no vendor call.

pub mod active_watch;
pub mod bars;
pub mod config;
pub mod core_api_client;
pub mod driver;
pub mod heartbeat;
pub mod registry_client;
pub mod sink;
pub mod spec_boot;
pub mod state;
pub mod warmup;
