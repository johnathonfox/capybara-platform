//! [`BusMessage`] binds each wire type to its topic and partition key, so the
//! producer and consumer never have to be told which topic a message belongs to
//! or how to route it. The `instrument_id` is the partition key on every topic.

use contracts::proto::broker::BrokerOrderUpdate;
use contracts::proto::market::{Bar, CryptoMid, Quote, Trade, TradeCorrection};
use contracts::proto::orders::{OrderEvent, RejectionEvent};

use crate::topics;

/// A prost wire type that has a home topic and a partition key.
///
/// Implemented only for the canonical `contracts` payloads — this is what keeps
/// [`crate::Producer`] and [`crate::Consumer`] from producing a `Trade` onto the
/// quotes topic or keying by the wrong field.
pub trait BusMessage: prost::Message + Default {
    /// The topic this message type is published on.
    const TOPIC: &'static str;

    /// The partition key — always the canonical `instrument_id`.
    fn partition_key(&self) -> &str;
}

impl BusMessage for Trade {
    const TOPIC: &'static str = topics::TRADES;
    fn partition_key(&self) -> &str {
        &self.instrument_id
    }
}

impl BusMessage for TradeCorrection {
    const TOPIC: &'static str = topics::TRADE_CORRECTIONS;
    fn partition_key(&self) -> &str {
        &self.instrument_id
    }
}

impl BusMessage for Quote {
    const TOPIC: &'static str = topics::QUOTES;
    fn partition_key(&self) -> &str {
        &self.instrument_id
    }
}

// NOTE: `Bar` routes to the 1m topic. That is the only bar topic in v1, and the
// phase-1 aggregator only emits 1m bars. When other spans (e.g. `1d`) ship they
// get their own topic (`md.bars.1d.v1`) and a distinct message type or wrapper —
// do not reuse this impl for non-1m bars.
impl BusMessage for Bar {
    const TOPIC: &'static str = topics::BARS_1M;
    fn partition_key(&self) -> &str {
        &self.instrument_id
    }
}

impl BusMessage for CryptoMid {
    const TOPIC: &'static str = topics::CRYPTO_MID;
    fn partition_key(&self) -> &str {
        &self.instrument_id
    }
}

impl BusMessage for OrderEvent {
    const TOPIC: &'static str = topics::ORDER_EVENTS;
    fn partition_key(&self) -> &str {
        &self.instrument_id
    }
}

// A broker update may arrive for a symbol the registry doesn't know (unlisted or
// legacy), leaving `instrument_id` empty. We still need a deterministic partition
// key so every update for one broker order lands on the same partition in order,
// so fall back to `broker_order_id` when the instrument is unknown.
impl BusMessage for BrokerOrderUpdate {
    const TOPIC: &'static str = topics::BROKER_ORDER_UPDATES;
    fn partition_key(&self) -> &str {
        if self.instrument_id.is_empty() {
            &self.broker_order_id
        } else {
            &self.instrument_id
        }
    }
}

// A rejection may carry an empty instrument_id (unknown symbol was itself the
// reason), so fall back to client_order_id to keep one order's events together.
impl BusMessage for RejectionEvent {
    const TOPIC: &'static str = topics::ORDER_REJECTIONS;
    fn partition_key(&self) -> &str {
        if self.instrument_id.is_empty() {
            &self.client_order_id
        } else {
            &self.instrument_id
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message as _;

    #[test]
    fn each_type_maps_to_its_topic() {
        assert_eq!(Trade::TOPIC, "md.trades.v1");
        assert_eq!(TradeCorrection::TOPIC, "md.trade_corrections.v1");
        assert_eq!(Quote::TOPIC, "md.quotes.v1");
        assert_eq!(Bar::TOPIC, "md.bars.1m.v1");
        assert_eq!(CryptoMid::TOPIC, "md.crypto_mid.v1");
        assert_eq!(OrderEvent::TOPIC, "oms.order_events.v1");
        assert_eq!(BrokerOrderUpdate::TOPIC, "broker.order_updates.v1");
    }

    #[test]
    fn broker_update_partition_key_falls_back_to_broker_order_id() {
        // Known instrument → key on the canonical id.
        let listed = BrokerOrderUpdate {
            instrument_id: "BTC-USD.X".into(),
            broker_order_id: "abc-123".into(),
            ..Default::default()
        };
        assert_eq!(listed.partition_key(), "BTC-USD.X");

        // Unknown/unlisted symbol leaves instrument_id empty → key on the broker
        // order id so every update for one order still lands on one partition.
        let unlisted = BrokerOrderUpdate {
            instrument_id: String::new(),
            broker_order_id: "abc-123".into(),
            ..Default::default()
        };
        assert_eq!(unlisted.partition_key(), "abc-123");
    }

    #[test]
    fn partition_key_is_the_instrument_id() {
        let trade = Trade {
            instrument_id: "AAPL.US".into(),
            ..Default::default()
        };
        assert_eq!(trade.partition_key(), "AAPL.US");

        let mid = CryptoMid {
            instrument_id: "BTC-USD.X".into(),
            ..Default::default()
        };
        assert_eq!(mid.partition_key(), "BTC-USD.X");
    }

    #[test]
    fn rejection_event_maps_to_its_topic_and_keys() {
        use contracts::proto::orders::RejectionEvent;
        assert_eq!(RejectionEvent::TOPIC, "oms.rejections.v1");
        let known = RejectionEvent {
            instrument_id: "AAPL.US".into(),
            client_order_id: "capy-1".into(),
            ..Default::default()
        };
        assert_eq!(known.partition_key(), "AAPL.US");
        let unknown = RejectionEvent {
            instrument_id: String::new(),
            client_order_id: "capy-1".into(),
            ..Default::default()
        };
        assert_eq!(unknown.partition_key(), "capy-1");
    }

    #[test]
    fn encode_decode_round_trips_the_payload() {
        let trade = Trade {
            instrument_id: "AAPL.US".into(),
            price: "100.25".into(),
            size: "10".into(),
            seq: 7,
            ..Default::default()
        };
        let bytes = trade.encode_to_vec();
        let back = Trade::decode(bytes.as_slice()).expect("decodes");
        assert_eq!(trade, back);
    }
}
