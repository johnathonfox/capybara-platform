//! The brief worker (DECISIONS 22): authors a strategy for an operator's
//! brief, on demand, through the same pipeline and promotion path as the
//! scheduled factory. Off unless `BRIEF_WORKER_ENABLED=true`.
pub mod client;
pub mod recorder;
pub mod status;
pub mod worker;
