//! Read-only order-path panels: the pure merge logic behind the orders
//! blotter and the positions panel.
//!
//! Everything here is a pure function over plain data — no rsx, no signals,
//! no I/O — so the rules that decide what an operator sees are unit-tested
//! rather than inferred from a rendered page. The screen that consumes them
//! is `crate::screens::trading`.
//!
//! Most of this module is the read-only merge logic behind the two panels.
//! `action` and `cancel` are the exception, added in SP3 Branch 4: they are the
//! pure decision logic behind the positions panel's per-row **Close** and
//! **Cancel-open-orders** affordances. They still contain no I/O — they decide
//! *whether* and *with what key* a mutating call fires; `crate::api` makes it.
//!
//! In particular, `blotter::merge_orders` is deliberately NOT given an
//! optimistic "pending" row for a just-submitted order. Its merge is a
//! `ts_ns` comparison, so a fabricated client-side timestamp would either
//! suppress the real `order.update` frame (if it were in the future) or render
//! invisibly (if in the past). The websocket picks the order up the moment
//! core-api accepts it, which is the correct source.

pub mod action;
pub mod blotter;
pub mod cancel;
pub mod gap;
/// Idempotency keys the broker may already be holding, keyed by
/// `(instrument_id, action)` and outliving every arm. Split out of `action`
/// because the key's lifetime is **not** the arm's — that coupling was the
/// shared root of B4-BL1..B4-BL4.
pub mod live_keys;
pub mod positions;
pub mod protection;
