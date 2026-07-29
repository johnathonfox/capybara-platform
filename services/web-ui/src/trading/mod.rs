//! Read-only order-path panels: the pure merge logic behind the orders
//! blotter and the positions panel.
//!
//! Everything here is a pure function over plain data — no rsx, no signals,
//! no I/O — so the rules that decide what an operator sees are unit-tested
//! rather than inferred from a rendered page. The screen that consumes them
//! is `crate::screens::trading`.
//!
//! Nothing in this module can place, modify, cancel, or close an order. The
//! order ticket is SP3 Branch 3; Close and Cancel-open-orders are Branch 4.

pub mod blotter;
pub mod positions;
