//! The order management system: consume broker order updates, maintain the
//! authoritative per-order state machine, emit `orders.OrderEvent`.
//!
//! - [`status`]: pure event-string → `Status` mapping + the monotonic guard.
//! - [`state`]: pure fold of one `BrokerOrderUpdate` into `(OrderState, emit?)`.
//! - [`db`]: Postgres projection + idempotency ledger (the I/O shell).
//! - [`consume`]: the manual-commit consume loop wiring it together.

pub mod consume;
pub mod db;
pub mod state;
pub mod status;
