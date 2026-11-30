//! The index watch's news triage (DECISIONS 44): the worker that labels each
//! polled news item for the SOXL desk's underlying stocks. Nothing here can
//! place an order or decide an alert: the only outputs are two closed labels
//! and a one-line note per item, to core-api, which decides by its own rule
//! whether the item reaches the operator's phone.
//!
//! And the 30-minute sweep (DECISIONS 45, W5): a desk read from core-api's
//! frozen snapshot, which core-api turns into a recommendation when it
//! changes. Recommendations only; nothing here touches an order.

pub mod sweep;
pub mod triage;
pub mod worker;
