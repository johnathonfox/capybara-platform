//! Overnight gap statistics for `F-11`.
//!
//! A protective stop does not fire outside regular hours — it defers to the
//! open — so a position carried overnight is protected at the OPENING PRINT,
//! not at the stop level. On a 3x ETF those differ by a lot roughly one night
//! in five. This crate measures by how much, so the order path can bound it.

pub mod gap;
pub mod measure;
pub mod sessions;
