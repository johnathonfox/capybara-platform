//! idea-scout (PLAN B4, DECISIONS 21): finds trade-idea candidates after the
//! close and gathers the context an agent committee reads. It never places an
//! order and never calls a model; core-api owns every idea's state.

pub mod config;
pub mod context;
pub mod core_api;
pub mod dryrun;
pub mod facts;
pub mod filters;
pub mod scan;
pub mod screener;
pub mod status;
pub mod swing;
pub mod universe;
