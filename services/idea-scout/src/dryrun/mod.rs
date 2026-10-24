//! The swing funnel's dry run (F-44 D slice 3,
//! `docs/superpowers/specs/2026-10-23-f44d-scout-swing-funnel-design.md`,
//! "Judged before the morning scan uses it"): both funnels replayed on past
//! sessions, printed as JSON lines ([`lines`]), then joined with the stored
//! ideas and judged against the pre-registered criteria ([`compare`]).
//! Neither part calls a model, and `compare` needs no vendor and no
//! database.

pub mod compare;
pub mod lines;
