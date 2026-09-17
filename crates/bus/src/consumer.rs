//! Typed consumer. A `Consumer<M>` is subscribed to exactly `M::TOPIC` and
//! decodes each record into `M`, so a consumer can't accidentally read bytes as
//! the wrong type.

use std::marker::PhantomData;
use std::time::Duration;

use rdkafka::config::ClientConfig;
use rdkafka::consumer::{CommitMode, Consumer as _, StreamConsumer};
use rdkafka::message::Message as _;
use rdkafka::topic_partition_list::{Offset, TopicPartitionList};

use crate::error::BusError;
use crate::message::BusMessage;

/// Where a consumed record sat on its topic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub partition: i32,
    pub offset: i64,
}

/// One partition's committed position plus the caller's metadata string.
///
/// `next_offset` is the offset consumption resumes FROM after a restart (Kafka
/// convention: one past the last record the caller has fully handled).
/// `metadata` rides along in the broker's offset store, so a consumer can
/// checkpoint a little state atomically with its position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionCommit {
    pub partition: i32,
    pub next_offset: i64,
    pub metadata: String,
}

/// A type-safe wrapper over an rdkafka [`StreamConsumer`], pinned to one topic.
pub struct Consumer<M: BusMessage> {
    inner: StreamConsumer,
    _marker: PhantomData<M>,
}

impl<M: BusMessage> Consumer<M> {
    /// Join consumer `group` on `brokers` and subscribe to `M::TOPIC`. Starts at
    /// the earliest offset so a fresh group replays existing history.
    pub fn subscribe(brokers: &str, group: &str) -> Result<Self, BusError> {
        let inner = Self::build(brokers, group, true)?;
        Ok(Self {
            inner,
            _marker: PhantomData,
        })
    }

    /// Like [`subscribe`](Self::subscribe) but with auto-commit **off**. The
    /// caller commits offsets explicitly via [`commit`](Self::commit) only after
    /// durably handling a batch, giving at-least-once delivery to a sink.
    pub fn subscribe_manual(brokers: &str, group: &str) -> Result<Self, BusError> {
        let inner = Self::build(brokers, group, false)?;
        Ok(Self {
            inner,
            _marker: PhantomData,
        })
    }

    /// Build and subscribe a `StreamConsumer` for `M::TOPIC`, shared by
    /// [`subscribe`](Self::subscribe) and [`subscribe_manual`](Self::subscribe_manual).
    fn build(brokers: &str, group: &str, auto_commit: bool) -> Result<StreamConsumer, BusError> {
        let inner: StreamConsumer = ClientConfig::new()
            .set("bootstrap.servers", brokers)
            .set("group.id", group)
            .set(
                "enable.auto.commit",
                if auto_commit { "true" } else { "false" },
            )
            .set("auto.offset.reset", "earliest")
            .create()?;
        inner.subscribe(&[M::TOPIC])?;
        Ok(inner)
    }

    /// Commit the current consumer position (offsets of everything received so
    /// far). Blocks until the broker acknowledges the commit, so a failure here
    /// is a real, surfaced error rather than a false positive. Call only after
    /// the corresponding records are durably persisted.
    pub fn commit(&self) -> Result<(), BusError> {
        self.inner.commit_consumer_state(CommitMode::Sync)?;
        Ok(())
    }

    /// Commit exactly `commits` (with their metadata) for `M::TOPIC`, rather
    /// than everything received. For a consumer whose handled position trails
    /// what it has read. Blocks until the broker acknowledges.
    pub fn commit_partitions(&self, commits: &[PartitionCommit]) -> Result<(), BusError> {
        if commits.is_empty() {
            return Ok(());
        }
        let mut tpl = TopicPartitionList::new();
        for c in commits {
            tpl.add_partition_offset(M::TOPIC, c.partition, Offset::Offset(c.next_offset))?;
            if let Some(mut elem) = tpl.find_partition(M::TOPIC, c.partition) {
                elem.set_metadata(c.metadata.as_str());
            }
        }
        self.inner.commit(&tpl, CommitMode::Sync)?;
        Ok(())
    }

    /// This group's committed position and metadata for every partition of
    /// `M::TOPIC` that has one. A partition never committed is omitted.
    pub fn committed_partitions(
        &self,
        timeout: Duration,
    ) -> Result<Vec<PartitionCommit>, BusError> {
        let mut tpl = TopicPartitionList::new();
        for partition in self.partitions(timeout)? {
            tpl.add_partition(M::TOPIC, partition);
        }
        let committed = self.inner.committed_offsets(tpl, timeout)?;
        Ok(committed
            .elements_for_topic(M::TOPIC)
            .into_iter()
            .filter_map(|e| match e.offset() {
                Offset::Offset(next_offset) => Some(PartitionCommit {
                    partition: e.partition(),
                    next_offset,
                    metadata: e.metadata().to_string(),
                }),
                _ => None,
            })
            .collect())
    }

    /// One past the newest record on `partition` of `M::TOPIC`, asked of the
    /// broker now. A blocking network call.
    pub fn high_watermark(&self, partition: i32, timeout: Duration) -> Result<i64, BusError> {
        let (_low, high) = self.inner.fetch_watermarks(M::TOPIC, partition, timeout)?;
        Ok(high)
    }

    fn partitions(&self, timeout: Duration) -> Result<Vec<i32>, BusError> {
        let metadata = self.inner.fetch_metadata(Some(M::TOPIC), timeout)?;
        Ok(metadata
            .topics()
            .iter()
            .filter(|t| t.name() == M::TOPIC)
            .flat_map(|t| t.partitions().iter().map(|p| p.id()))
            .collect())
    }

    /// Await and decode the next record, with where it sat on the topic.
    pub async fn recv_positioned(&self) -> Result<(M, Position), BusError> {
        let msg = self.inner.recv().await?;
        let position = Position {
            partition: msg.partition(),
            offset: msg.offset(),
        };
        let payload = msg
            .payload()
            .ok_or(BusError::EmptyPayload { topic: M::TOPIC })?;
        let decoded = M::decode(payload).map_err(|source| BusError::Decode {
            topic: M::TOPIC,
            source,
        })?;
        Ok((decoded, position))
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
