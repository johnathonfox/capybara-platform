//! The order ticket's pure core: everything the ticket decides, in plain
//! functions over plain data.
//!
//! No rsx, no signals, no I/O, no clock, no browser API — so the rules that
//! decide what an operator sees, what gets sent to the broker, and whether a
//! second click can place a second order are unit-tested rather than inferred
//! from a rendered page. Every module here compiles for
//! `wasm32-unknown-unknown`.
//!
//! - [`id`]: the client-minted `client_order_id` (the idempotency key).
//! - [`request`]: the `POST /orders` body, mirroring core-api's
//!   `risk::request::OrderRequest` field-for-field.
//! - [`geometry`]: the review panel's recomputed numbers, in `Decimal`.
//!   A **sibling** of `crates/promotion/src/geometry.rs`, never a parent —
//!   read that module's doc before touching either.
//! - [`ticket`]: the editable draft, its advisory validation, and the
//!   `time_in_force` derivation (spec finding I4).
//! - [`state`]: Editing → Reviewing → Submitting → Settled, the synchronous
//!   double-submit guard, and the response classifier.
//!
//! The screen that consumes all of it is `crate::components::order_ticket`,
//! mounted by `crate::screens::trading`.

pub mod geometry;
pub mod id;
pub mod request;
pub mod state;
pub mod ticket;
