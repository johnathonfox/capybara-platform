//! Generated types for everything under `contracts/` — the language-neutral
//! source of truth (see /CLAUDE.md).
//!
//! - `proto`: prost-generated market + order wire types (decimal-as-string).
//! - `spec`: strict serde structs + JSON Schema validation for strategy specs.
//! - `registry`: the instrument registry loader, including slashless
//!   order-stream symbol normalization (docs/legacy/LESSONS.md).

/// prost-generated wire types. Money and sizes are decimal strings on the wire.
pub mod proto {
    pub mod market {
        include!(concat!(env!("OUT_DIR"), "/market.v1.rs"));
    }
    pub mod orders {
        include!(concat!(env!("OUT_DIR"), "/orders.v1.rs"));
    }
    pub mod broker {
        include!(concat!(env!("OUT_DIR"), "/broker.v1.rs"));
    }
}

pub mod registry;
pub mod spec;

#[cfg(test)]
mod proto_tests {
    use super::proto::market::{Source, Trade};
    use prost::Message;

    #[test]
    fn trade_round_trips_through_prost() {
        let t = Trade {
            instrument_id: "AAPL.US".into(),
            source: Source::AlpacaSip as i32,
            ts_event_ns: 1_700_000_000_000_000_000,
            ts_recv_ns: 1_700_000_000_000_050_000,
            price: "100.25".into(),
            size: "10".into(),
            seq: 7,
        };
        let back = Trade::decode(t.encode_to_vec().as_slice()).unwrap();
        assert_eq!(t, back);
        assert_eq!(back.source, Source::AlpacaSip as i32);
    }
}
