//! [`BusMessage`] binds each wire type to its topic and partition key, so the
//! producer and consumer never have to be told which topic a message belongs to
//! or how to route it. The `instrument_id` is the partition key on every topic.

use contracts::proto::market::{Bar, CryptoMid, Quote, Trade};
use contracts::proto::orders::OrderEvent;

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

#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message as _;

    #[test]
    fn each_type_maps_to_its_topic() {
        assert_eq!(Trade::TOPIC, "md.trades.v1");
        assert_eq!(Quote::TOPIC, "md.quotes.v1");
        assert_eq!(Bar::TOPIC, "md.bars.1m.v1");
        assert_eq!(CryptoMid::TOPIC, "md.crypto_mid.v1");
        assert_eq!(OrderEvent::TOPIC, "oms.order_events.v1");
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
