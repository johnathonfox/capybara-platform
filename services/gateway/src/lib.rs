//! Client websocket fan-out (slice G): snapshot-then-stream from the Redis
//! last-value cache, conflated deltas for humans, over one authenticated ws.
//! Read-only — consumes bus topics + serves clients; never writes the order path.

pub mod auth;
pub mod config;
pub mod conflate;
pub mod events;
pub mod ingest;
pub mod lvc;
pub mod positions;
pub mod snapshot;
pub mod ws;
