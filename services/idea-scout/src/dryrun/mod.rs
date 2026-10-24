//! The swing funnel's dry run (F-44 D slice 3,
//! `docs/superpowers/specs/2026-10-23-f44d-scout-swing-funnel-design.md`,
//! "Judged before the morning scan uses it"): both funnels replayed on past
//! sessions ([`run`], through the sources a replay can trust, [`replay`]),
//! printed as JSON lines ([`lines`]), then joined with the stored ideas and
//! judged against the pre-registered criteria ([`compare`]). Neither part
//! calls a model or core-api, and `compare` needs no vendor and no
//! database. [`calendar`] is the ETF look-through's earnings-calendar probe
//! (slice S1), in the same binary for the same harness mode.

pub mod calendar;
pub mod compare;
#[cfg(test)]
mod fakes;
pub mod lines;
pub mod replay;
pub mod run;
