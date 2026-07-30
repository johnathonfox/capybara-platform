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
//! `cancel::cancel_all` (account-wide `DELETE /v2/orders`) has exactly ONE
//! caller: `/admin/orders/cancel-all`, where cancelling everything
//! indiscriminately is the whole point. It is NOT used by
//! `panic::panic_all`'s post-sweep mop-up, and must never be again — that
//! used to be true (an earlier version of the mop-up called it), and it was
//! a real bug: an unfiltered account-wide cancel cannot tell the sweep's own
//! just-submitted closes apart from anything else, and cannot tell an
//! unenumerated instrument's live bracket legs apart from a genuinely stray
//! order either. The mop-up now lists open orders first
//! (`TradingClient::list_open_orders`) and cancels only the complement of
//! two exclusion sets built from real data (`cancel_scope::ids_to_mop_up`) —
//! see `panic::panic_all`'s and `panic::mop_up`'s doc comments for exactly
//! what those exclusions are and why. If you are reading this because the
//! mop-up looks like it could be "simplified" back to `cancel::cancel_all`:
//! it was, once, and doing so silently strips protection from positions the
//! per-instrument sweep never touched. Read `panic::panic_all`'s doc in full
//! before changing this.

pub mod cancel;
pub mod db;
pub mod flatten;
pub mod guard;
pub mod http;
pub mod panic;
pub mod panic_guard;
pub mod panic_report;

pub use http::{router, AdminState};
