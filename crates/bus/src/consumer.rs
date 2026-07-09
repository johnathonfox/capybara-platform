//! Typed consumer. A `Consumer<M>` is subscribed to exactly `M::TOPIC` and
//! decodes each record into `M`, so a consumer can't accidentally read bytes as
//! the wrong type.

use std::marker::PhantomData;

use rdkafka::config::ClientConfig;
use rdkafka::consumer::{Consumer as _, StreamConsumer};
use rdkafka::message::Message as _;

use crate::error::BusError;
use crate::message::BusMessage;

/// A type-safe wrapper over an rdkafka [`StreamConsumer`], pinned to one topic.
pub struct Consumer<M: BusMessage> {
    inner: StreamConsumer,
    _marker: PhantomData<M>,
}

impl<M: BusMessage> Consumer<M> {
    /// Join consumer `group` on `brokers` and subscribe to `M::TOPIC`. Starts at
    /// the earliest offset so a fresh group replays existing history.
    pub fn subscribe(brokers: &str, group: &str) -> Result<Self, BusError> {
        let inner: StreamConsumer = ClientConfig::new()
            .set("bootstrap.servers", brokers)
            .set("group.id", group)
            .set("enable.auto.commit", "true")
            .set("auto.offset.reset", "earliest")
            .create()?;
        inner.subscribe(&[M::TOPIC])?;
        Ok(Self {
            inner,
            _marker: PhantomData,
        })
    }

    /// Await and decode the next record on this topic.
    pub async fn recv(&self) -> Result<M, BusError> {
        let msg = self.inner.recv().await?;
        let payload = msg
            .payload()
            .ok_or(BusError::EmptyPayload { topic: M::TOPIC })?;
        M::decode(payload).map_err(|source| BusError::Decode {
            topic: M::TOPIC,
            source,
        })
    }
}
