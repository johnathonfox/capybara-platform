//! Admin settings (DECISIONS 26; operator request 2026-10-24): operational
//! switches an admin flips in the web UI, stored here with every change to
//! them (who, when, old and new). The first is `idea_daily_scan`, which
//! pauses idea-scout's daily scan and the committee's grading of scan ideas
//! (`ideas::http::candidates`, `ideas::db::claim_analysis` and
//! `claim_context` read it).
//!
//! A setting may only narrow what env and the overlay values arm, or choose
//! among options they arm; it never arms anything, and none sits in an order
//! path. An unset key reads as its default.
//!
//! Mounted unconditionally, beside the other pool-only routes: not inside
//! `admin::router`, which exists only with the submission arm. The wire
//! types and the allow-list live in `contracts::admin_settings`, shared with
//! idea-scout and the web UI.
pub mod db;
pub mod http;

pub use http::router;
