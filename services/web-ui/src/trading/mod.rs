//! Read-only order-path panels: the pure merge logic behind the orders
//! blotter and the positions panel.
//!
//! Everything here is a pure function over plain data — no rsx, no signals,
//! no I/O — so the rules that decide what an operator sees are unit-tested
//! rather than inferred from a rendered page. The screen that consumes them
//! is `crate::screens::trading`.
//!
//! Nothing in this module can place, modify, cancel, or close an order — it is
//! the read-only merge logic behind the two panels, and it stays that way. The
//! order ticket landed in SP3 Branch 3 and lives in `crate::order` (pure) and
//! `crate::components::order_ticket` (UI); Close and Cancel-open-orders are
//! Branch 4.
//!
//! In particular, `blotter::merge_orders` is deliberately NOT given an
//! optimistic "pending" row for a just-submitted order. Its merge is a
//! `ts_ns` comparison, so a fabricated client-side timestamp would either
//! suppress the real `order.update` frame (if it were in the future) or render
//! invisibly (if in the past). The websocket picks the order up the moment
//! core-api accepts it, which is the correct source.

pub mod blotter;
pub mod positions;
