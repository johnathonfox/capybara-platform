//! Trade ideas (PLAN B2, DECISIONS 21): storage, state machine, routes and
//! expiry for v1's opportunities flow.
//!
//! Who does what:
//! - **idea-scout** (service token) posts scan candidates, claims ideas that
//!   need context, and stores the context snapshot.
//! - **agent-runner** (service token) claims a ready idea, runs the
//!   committee, and posts the result or a failure.
//! - **core-api** re-runs the deterministic gate (`crates/trade-idea`) on every
//!   result against the context IT stored, and records its own verdict. A
//!   service token can't self-assert "passed".
//! - **The operator** (human session) asks for an analysis, dismisses, or
//!   loads an idea into the order ticket. Only the operator's own submit ever
//!   sends an order; nothing here touches the order path.
//!
//! **The daily scan's pause** (DECISIONS 26, `crate::settings`): while an
//! admin has paused it, `/ideas/candidates` answers 409 `scan_paused`, and
//! neither claim hands out a scan idea unless the operator asked for it with
//! Analyze (`requested_by`). Ad hoc ideas run as ever.
pub mod config;
pub mod db;
pub mod gate;
pub mod guard;
pub mod http;
pub mod state;
pub mod status;
pub mod sweep;

pub use config::IdeasConfig;
pub use http::{router, IdeasState};
