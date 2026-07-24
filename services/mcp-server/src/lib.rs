//! MCP server library: config + the core-api HTTP client. `main.rs` wires
//! these into the standard service runtime; MCP tools/transport land in
//! Tasks 4-6.

pub mod config;
pub mod core_client;
