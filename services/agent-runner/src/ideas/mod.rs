//! Trade ideas (PLAN B6, DECISIONS 21): the committee that turns a stored
//! idea context into a TradeIdea, and the worker that runs it against
//! core-api. Agents propose; the operator submits. Nothing here can place an
//! order: the only outputs are a JSON idea and a run report to core-api.

pub mod brief;
pub mod client;
pub mod committee;
pub mod replay;
pub mod status;
pub mod worker;
