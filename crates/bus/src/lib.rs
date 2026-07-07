//! Topic constants and typed producers/consumers for the stream bus.
//! Topics: md.trades.v1, md.quotes.v1, md.bars.1m.v1, md.crypto_mid.v1,
//! oms.order_events.v1 — partition key = instrument_id. Additive-only
//! within a version; breaking changes mint vN+1 (CI enforces). Phase 1.
