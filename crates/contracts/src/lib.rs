//! Generated types for everything under `contracts/` — the language-neutral
//! source of truth (see /CLAUDE.md).
//!
//! - `proto`: prost-generated market + order wire types (decimal-as-string).
//! - `spec`: strict serde structs + JSON Schema validation for strategy specs.
//! - `idea`: strict trade-idea types + JSON Schema validation (DECISIONS 21).
//! - `registry`: the instrument registry loader, including slashless
//!   order-stream symbol normalization (docs/legacy/LESSONS.md).
//! - `ws`: hand-written client-websocket wire types for the order path
//!   (order/position updates), shared by the gateway and web-ui. Unlike
//!   `proto` these are not generated — they are the *only* definition, so a
//!   change here is a change to the wire and follows the same additive-only
//!   rule (CLAUDE.md principle #3).
//! - `feeds`: hand-written `GET /feeds` report (gap #56): what feed-handlers
//!   armed at boot, shared by core-api's pass-through and web-ui. Same
//!   additive-only rule as `ws`.
//! - `idea_ops`: hand-written status of the trade-idea pipeline (UI gaps #69,
//!   #74–#77): the committee worker's and the scanner's own reports, and
//!   core-api's cross-idea run log. Same additive-only rule.
//! - `brief_ops`: hand-written strategy briefs (DECISIONS 22): the operator's
//!   request to author a strategy, the brief worker's report, core-api's
//!   verdict views. Same additive-only rule.
//! - `admin_settings`: hand-written admin settings (DECISIONS 26): the
//!   operational switches an admin flips, their allow-list, core-api's views
//!   and history. Same additive-only rule.
//! - `levels_ask`: hand-written "Ask the analyst" for a bracket's levels
//!   (DECISIONS 24): the ask, the analyst's facts and proposal, core-api's
//!   check. Same additive-only rule.
//! - `factory_run`: hand-written record of one scheduled-factory run: outcome,
//!   cost and the agents behind it. Same additive-only rule.
//! - `watch`: hand-written index watch (DECISIONS 44): the price events,
//!   news and triage, and board of trends for the SOXL desk's underlying
//!   stocks. Same additive-only rule.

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

pub mod admin_settings;
pub mod brief_ops;
pub mod factory_run;
pub mod feeds;
pub mod followed;
pub mod idea;
pub mod idea_ops;
pub mod levels_ask;
pub mod registry;
pub mod run_fingerprint;
pub mod scan;
pub mod spec;
pub mod watch;
pub mod ws;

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
            exchange: "V".into(),
            conditions: vec!["@".into(), "I".into()],
            tape: "C".into(),
        };
        let back = Trade::decode(t.encode_to_vec().as_slice()).unwrap();
        assert_eq!(t, back);
        assert_eq!(back.source, Source::AlpacaSip as i32);
    }
}
