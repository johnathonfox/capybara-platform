//! The swing funnel, `swing_v1` (F-44 D,
//! `docs/superpowers/specs/2026-10-23-f44d-scout-swing-funnel-design.md`),
//! selected by `IDEA_SCAN_FUNNEL=swing`. The movers funnel (`scan.rs`) is
//! untouched and stays the default.
//!
//! Stage 1 keeps liquid shares from the whole market's bars, the broker's
//! asset list and the universe facts; stage 2 reads each shortlisted
//! symbol's daily bars and the market's corporate actions, and admits a
//! symbol only with a named setup that meets the manager's and the gate's
//! own limits. Deterministic end to end; no model picks anything.

pub mod indicators;
pub mod names;
pub mod score;
pub mod setups;
pub mod stage1;
pub mod stage2;
