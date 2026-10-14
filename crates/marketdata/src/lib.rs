//! Vendor-frame normalizers and decimal helpers. Money is never a float:
//! decimal strings on the wire, rust_decimal in code. Vendors send money as
//! JSON numbers (data streams) or quoted strings (order/REST) — parse at the
//! boundary (docs/legacy/LESSONS.md). Phase 1.

#[cfg(feature = "alpaca")]
pub mod alpaca;
pub mod bars;
pub mod binance;
pub mod broker_orders;
pub mod capture;
pub mod coinbase;
pub mod crypto_mid;
pub mod decimal;
pub mod eligibility;
pub mod kraken;
pub mod quote_error;
pub mod time;
