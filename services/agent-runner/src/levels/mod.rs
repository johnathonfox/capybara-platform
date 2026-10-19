//! "Ask the analyst" for a bracket's levels (DECISIONS 24): the worker that
//! answers an operator's ask from the order ticket with one model call.
//! Agents propose; the operator decides. Nothing here can place an order: the
//! only outputs are a proposed stop and target, and a run report, to
//! core-api, which checks the proposal before the ticket offers it.

pub mod analyst;
pub mod client;
pub mod worker;
