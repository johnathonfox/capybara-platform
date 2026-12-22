//! MCP server library: config + the core-api HTTP client + the read/action
//! tool router. `main.rs` wires these into the standard service runtime;
//! the combined router + transport land in Task 6.

pub mod auth;
pub mod bars;
pub mod config;
pub mod core_client;
pub mod research;
pub mod server;
pub mod tools;
