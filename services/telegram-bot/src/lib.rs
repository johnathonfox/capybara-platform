//! telegram-bot: the operator's phone, as a thin client of core-api.
//!
//! Design: `docs/superpowers/specs/2026-10-22-telegram-bot-design.md`. In the
//! `mcp-server` mould: zero trading logic, every read a 1:1 forward to a
//! core-api route, health-only when unarmed or when a credential is missing
//! (the warning names the variable, never its value). It links no broker or
//! vendor client (`scripts/check_vendor_isolation.py` holds it to that), calls
//! no LLM, and in this slice can mutate nothing: it alerts and it answers
//! read-only commands.
//!
//! The pure parts are modules of their own so they are unit-tested without a
//! network: the sender gate (`gate`), the alert state machine
//! (`alerts::state`), the evaluators that turn core-api JSON into
//! observations (`alerts::watch`), command parsing and symbol resolution
//! (`commands`), and rendering (`render`).

pub mod alerts;
pub mod bot;
pub mod commands;
pub mod config;
pub mod core;
pub mod gate;
pub mod render;
