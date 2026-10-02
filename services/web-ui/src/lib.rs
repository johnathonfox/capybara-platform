//! web-ui library: the Dioxus app (routes, screens, components) plus the
//! gateway WebSocket client. `main.rs` is a thin binary entry point that
//! wires this into the server/WASM launch — split so `pub` items whose only
//! consumer is a not-yet-enabled build (e.g. `ws::protocol` before the
//! `web` feature is on) are recognized as public API surface instead of
//! tripping `dead_code` (same convention as `mcp-server`).

pub mod admin;
pub mod api;
pub mod app;
pub mod auth;
pub mod components;
pub mod csrf;
pub mod factory;
pub mod ideas;
pub mod order;
pub mod screens;
#[cfg(feature = "server")]
pub mod server;
/// T-BL1: renders an rsx tree to HTML in a host test. `#[cfg(test)]` — it is
/// never part of a shipped build.
#[cfg(test)]
pub mod testing;
pub mod trading;
pub mod ws;
