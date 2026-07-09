//! Typed producer. `send` picks the topic and partition key from the message's
//! [`BusMessage`] impl, so callers can't route a payload to the wrong topic.

use std::time::Duration;

use rdkafka::config::ClientConfig;
use rdkafka::producer::{FutureProducer, FutureRecord};
use rdkafka::util::Timeout;

use crate::error::BusError;
use crate::message::BusMessage;

/// How long a single `send` waits for broker acknowledgement before erroring.
/// Kept in step with `message.timeout.ms` below so the future can't outlive the
/// client's own delivery deadline.
const SEND_TIMEOUT: Duration = Duration::from_secs(5);

/// A thin, type-safe wrapper over an rdkafka [`FutureProducer`].
pub struct Producer {
    inner: FutureProducer,
}

impl Producer {
    /// Connect to `brokers` (comma-separated `host:port` list).
    pub fn connect(brokers: &str) -> Result<Self, BusError> {
        let inner = ClientConfig::new()
            .set("bootstrap.servers", brokers)
            .set("message.timeout.ms", "5000")
            .create()?;
        Ok(Self { inner })
    }

    /// Publish `msg` to its topic, keyed by `instrument_id`. Awaits broker
    /// acknowledgement so a returned `Ok` means the record was accepted.
    pub async fn send<M: BusMessage>(&self, msg: &M) -> Result<(), BusError> {
        let payload = msg.encode_to_vec();
        let key = msg.partition_key();
        let record = FutureRecord::to(M::TOPIC).key(key).payload(&payload);
        self.inner
            .send(record, Timeout::After(SEND_TIMEOUT))
            .await
            .map_err(|(source, _)| BusError::Send {
                topic: M::TOPIC,
                source,
            })?;
        Ok(())
    }
}
