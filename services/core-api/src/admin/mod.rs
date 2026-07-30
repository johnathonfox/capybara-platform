//! Emergency admin controls: `/admin/orders/cancel-all`, `/admin/positions/
//! flatten-all`, `/admin/panic`. Admin-gated (require_auth + require_admin);
//! shares D's `SubmitState` so closes/cancels go through the one paced broker
//! client. See docs/superpowers/specs/2026-07-16-emergency-controls-design.md.

pub mod cancel;
pub mod db;
pub mod flatten;
pub mod guard;
pub mod http;
pub mod panic;
pub mod panic_report;

pub use http::{router, AdminState};
