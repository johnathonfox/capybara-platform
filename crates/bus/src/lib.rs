//! Topic constants and typed producers/consumers for the stream bus.
//!
//! Topics live in [`topics`]; partition key = `instrument_id` everywhere so a
//! single instrument's events stay ordered on one partition. Every payload is a
//! prost-encoded `contracts` wire type — the [`BusMessage`] trait ties each type
//! to its topic and partition key so producing and consuming stay type-safe.
//!
//! Topic versions are additive-only within a version; breaking a payload mints
//! `vN+1` beside the old topic. CI enforces this at the wire-schema level
//! (`scripts/check_proto_additive.py`, run by the `contracts` job). Phase 1.

mod consumer;
mod error;
mod message;
mod producer;
pub mod topics;

pub use consumer::{Consumer, PartitionCommit, Position};
pub use error::BusError;
pub use message::BusMessage;
pub use producer::{Delivery, Producer};
