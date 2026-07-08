//! Errors surfaced by the typed producer/consumer. Library crate → `thiserror`
//! (per CLAUDE.md); binaries wrap these with `anyhow` at their edges.

use thiserror::Error;

/// Anything that can go wrong producing to or consuming from the bus.
#[derive(Debug, Error)]
pub enum BusError {
    /// Underlying librdkafka client/connection error.
    #[error("kafka client error: {0}")]
    Kafka(#[from] rdkafka::error::KafkaError),

    /// A record failed to reach the broker within the send timeout.
    #[error("send failed on {topic}: {source}")]
    Send {
        topic: &'static str,
        #[source]
        source: rdkafka::error::KafkaError,
    },

    /// A consumed record carried no payload bytes (e.g. a tombstone).
    #[error("message on {topic} had no payload")]
    EmptyPayload { topic: &'static str },

    /// Payload bytes were not a valid prost encoding of the expected type.
    #[error("failed to decode {topic} payload: {source}")]
    Decode {
        topic: &'static str,
        #[source]
        source: prost::DecodeError,
    },
}
