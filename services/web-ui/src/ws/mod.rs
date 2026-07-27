//! Gateway WebSocket client: pure protocol layer (`protocol`, WASM-safe,
//! unit-tested) plus the `web-sys`/`gloo-net` socket shell (`socket`, web
//! target only) that drives it into Dioxus signals.

pub mod candle;
pub mod protocol;

#[cfg(feature = "web")]
pub mod socket;
