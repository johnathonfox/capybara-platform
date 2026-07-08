//! Vendor-frame normalizers and decimal helpers. Money is never a float:
//! decimal strings on the wire, rust_decimal in code. Vendors send money
//! as quoted strings — parse at the boundary (docs/legacy/LESSONS.md). Phase 1.
