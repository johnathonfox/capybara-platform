//! Emergency admin controls: `/admin/orders/cancel-all`, `/admin/positions/
//! flatten-all`, `/admin/panic`. Admin-gated (require_auth + require_admin);
//! shares D's `SubmitState` so closes/cancels go through the one paced broker
//! client. See docs/superpowers/specs/2026-07-16-emergency-controls-design.md.
//!
//! **`/admin/panic` is sequenced per instrument** — cancel that instrument's
//! resting orders, close that position, move on — and it is NOT
//! cancel-all-then-flatten-all. The account-wide cancel kills every
//! broker-held bracket/OCO leg, i.e. the only protection every bot position
//! has (CLAUDE.md principle #6), so running it before a sequential flatten
//! left the whole book naked for the flatten's entire duration. Read
//! [`panic`]'s module doc before changing that ordering, and
//! [`crate::submit::cancel_scope`]'s before touching which symbol a cancel is
//! issued against.
//!
//! - [`panic`]: the sweep (impure).
//! - [`panic_report`]: the pure fold, including which instruments are reported
//!   `unprotected`.
//! - [`panic_guard`]: the server-side guard against a second, concurrent
//!   sweep — an in-flight guard, not a time-window cooldown; see its module
//!   doc for why.
//!
//! `cancel::cancel_all` (account-wide) survives for exactly one caller:
//! `/admin/orders/cancel-all`, where cancelling everything is the whole point.

pub mod cancel;
pub mod db;
pub mod flatten;
pub mod guard;
pub mod http;
pub mod panic;
pub mod panic_guard;
pub mod panic_report;

pub use http::{router, AdminState};
