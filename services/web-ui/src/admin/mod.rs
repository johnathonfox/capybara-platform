//! The admin panic surface: pure response classification (`panic`) and the
//! typed-phrase confirmation state machine (`confirm`).
//!
//! **This module deliberately surfaces core-api's error strings**, which every
//! other surface in this app is forbidden from doing — contrast
//! `crate::trading::cancel`, whose doc states the negative case explicitly
//! ("No server message ever escapes") and whose `CancelOutcome::Failed` carries
//! only a fixed `code` this module chose, never a string from the wire. The
//! exception here is scoped and reasoned: the panic screen is role-gated to
//! `admin` on a single-operator platform (CLAUDE.md #9), and its entire job in
//! an emergency is to tell that one operator exactly which positions may be
//! sitting with no stop and why. Replacing `"place_order: 403 ..."` with an
//! opaque code would delete the information the screen exists to deliver.
//!
//! **What is NOT relaxed:** every string renders as a **text node** — no
//! `dangerous_inner_html` on this screen, ever — and **nothing is logged**,
//! because logs are not admin-gated.

pub mod confirm;
pub mod history;
pub mod panic;
/// B5-BL1: keeps the last sweep's report across a reload. Split out of the
/// screen because the four questions it answers (scope, expiry, cross-tab
/// ownership, trustworthiness) are all argued in one place.
pub mod persist;
