//! Pre-trade risk engine (sub-project C): the pure, deterministic validator that
//! decides Accept/Reject for a proposed order before it is submitted to the
//! broker. No I/O and no LLM — the gateway/submission arm (D) sources the market
//! context and calls [`validate::evaluate`].
//!
//! - [`request`]: the `OrderRequest` DTO (serde; HTTP intake, not a bus topic).
//! - [`context`]: the injected `MarketContext` (quote touch, calendar, limits).
//! - [`decision`]: `Decision` / `Violation` — the reject contract D's DLQ records.
//! - [`validate`]: `evaluate` + the validator suite, grounded in LESSONS §2.

pub mod context;
pub mod decision;
pub mod gap_stats;
pub mod overnight_gap;
pub mod request;
pub mod shortability;
pub mod validate;
