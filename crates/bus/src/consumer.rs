//! Typed consumer. A `Consumer<M>` is subscribed to exactly `M::TOPIC` and
//! decodes each record into `M`, so a consumer can't accidentally read bytes as
//! the wrong type.

use std::marker::PhantomData;

use rdkafka::config::ClientConfig;
use rdkafka::consumer::{CommitMode, Consumer as _, StreamConsumer};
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

    /// Like [`subscribe`](Self::subscribe) but with auto-commit **off**. The
    /// caller commits offsets explicitly via [`commit`](Self::commit) only after
    /// durably handling a batch, giving at-least-once delivery to a sink.
    pub fn subscribe_manual(brokers: &str, group: &str) -> Result<Self, BusError> {
        let inner: StreamConsumer = ClientConfig::new()
            .set("bootstrap.servers", brokers)
            .set("group.id", group)
            .set("enable.auto.commit", "false")
            .set("auto.offset.reset", "earliest")
            .create()?;
        inner.subscribe(&[M::TOPIC])?;
        Ok(Self {
            inner,
            _marker: PhantomData,
        })
    }

    /// Commit the current consumer position (offsets of everything received so
    /// far). Call only after the corresponding records are durably persisted.
    pub fn commit(&self) -> Result<(), BusError> {
        self.inner.commit_consumer_state(CommitMode::Async)?;
        Ok(())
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
