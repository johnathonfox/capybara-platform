//! index-watch (DECISIONS 44): 24-hour monitoring of the SOXL desk's
//! underlying stocks, phase 1, with the desk paused. Price events from
//! snapshots, news from the vendor's feed, and the board of trends, all
//! posted to core-api. Alerts only: it never places, blocks or changes an
//! order, and never calls an LLM.
pub mod board;
pub mod calendar;
pub mod composite;
pub mod config;
pub mod core_api;
pub mod detect;
pub mod earnings;
pub mod fundamentals;
pub mod gaps;
pub mod grade;
pub mod news;
pub mod run;
pub mod scores;
pub mod shorts;
