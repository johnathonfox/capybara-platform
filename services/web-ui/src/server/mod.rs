//! Server-only modules: web-ui holds no credentials of its own. Everything
//! under here forwards the browser's core-api session cookie to core-api and
//! relays core-api's response back — core-api stays the sole auth authority
//! (CLAUDE.md principle #1). Gated as a whole so the WASM client build never
//! sees `reqwest`/server-only types.
#![cfg(feature = "server")]

pub mod headers;
pub mod origin;
pub mod proxy;
