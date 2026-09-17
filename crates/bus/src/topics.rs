//! Kafka/Redpanda topic names. The version suffix is part of the contract: a
//! breaking payload change mints the next version (e.g. `md.trades.v2`) beside
//! the old topic rather than mutating it. Partition key is `instrument_id` on
//! every topic (see [`crate::BusMessage`]).

/// Normalized trades, one per print. Payload: `contracts::proto::market::Trade`.
pub const TRADES: &str = "md.trades.v1";

/// Vendor amendments to trades already on [`TRADES`]: corrections, cancels,
/// errors (#113). Payload: `contracts::proto::market::TradeCorrection`.
pub const TRADE_CORRECTIONS: &str = "md.trade_corrections.v1";

/// Top-of-book quotes. Payload: `contracts::proto::market::Quote`.
pub const QUOTES: &str = "md.quotes.v1";

/// One-minute aggregated bars. Payload: `contracts::proto::market::Bar`.
pub const BARS_1M: &str = "md.bars.1m.v1";

/// Consolidated crypto mid + venue deviation. Payload: `market::CryptoMid`.
pub const CRYPTO_MID: &str = "md.crypto_mid.v1";

/// OMS order lifecycle events. Payload: `contracts::proto::orders::OrderEvent`.
pub const ORDER_EVENTS: &str = "oms.order_events.v1";

/// Faithful, normalized broker order-stream updates (Alpaca `trade_updates`).
/// Payload: `contracts::proto::broker::BrokerOrderUpdate`. Consumed by the OMS
/// (sub-project B) and reconciliation (E); produced by broker ingestion (A).
pub const BROKER_ORDER_UPDATES: &str = "broker.order_updates.v1";

/// Risk-engine rejections (orders that never reached the broker). Payload:
/// `contracts::proto::orders::RejectionEvent`. Produced by the submission arm
/// (sub-project D); a durable audit trail also lives in Postgres.
pub const ORDER_REJECTIONS: &str = "oms.rejections.v1";

/// Every topic this crate knows about — useful for admin/create-topic tooling.
pub const ALL: &[&str] = &[
    TRADES,
    TRADE_CORRECTIONS,
    QUOTES,
    BARS_1M,
    CRYPTO_MID,
    ORDER_EVENTS,
    BROKER_ORDER_UPDATES,
    ORDER_REJECTIONS,
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn topic_names_are_unique() {
        let unique: HashSet<_> = ALL.iter().collect();
        assert_eq!(unique.len(), ALL.len(), "duplicate topic name in ALL");
    }

    #[test]
    fn topic_names_carry_a_version_suffix() {
        for topic in ALL {
            assert!(topic.contains(".v"), "{topic} is missing a version suffix");
        }
    }
}
