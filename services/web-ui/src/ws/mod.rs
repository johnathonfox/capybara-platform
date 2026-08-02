//! Gateway WebSocket client: pure protocol layer (`protocol`, WASM-safe,
//! unit-tested) plus the `web-sys`/`gloo-net` socket shell (`socket`, web
//! target only) that drives it into Dioxus signals.

pub mod candle;
/// The connection lifecycle, WASM-free and host-tested (T-BL4, W-BL1).
/// Deliberately **not** `web`-gated — that gating is what left `socket`
/// untestable.
pub mod driver;
pub mod protocol;

#[cfg(feature = "web")]
pub mod socket;
