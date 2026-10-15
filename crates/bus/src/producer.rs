//! Typed producer. `send` picks the topic and partition key from the message's
//! [`BusMessage`] impl, so callers can't route a payload to the wrong topic.

use std::time::{Duration, Instant};

use rdkafka::config::ClientConfig;
use rdkafka::error::{KafkaError, RDKafkaErrorCode};
use rdkafka::producer::{DeliveryFuture, FutureProducer, FutureRecord};
use rdkafka::util::{AsyncRuntime, Timeout, TokioRuntime};

use crate::error::BusError;
use crate::message::BusMessage;

/// How long a single `send` waits for broker acknowledgement before erroring.
/// Kept in step with `message.timeout.ms` below so the future can't outlive the
/// client's own delivery deadline.
const SEND_TIMEOUT: Duration = Duration::from_secs(5);
/// How long [`Producer::enqueue`] waits between attempts while librdkafka's
/// local queue is full (it holds 100,000 messages by default, so this means
/// the broker has been unreachable for a while).
const QUEUE_FULL_RETRY: Duration = Duration::from_millis(10);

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

    /// [`connect`](Self::connect), for a producer that queues without waiting
    /// ([`enqueue`](Self::enqueue)) (BACKLOG `F-36`). One produce request in
    /// flight per broker connection, so a retried request cannot land behind a
    /// later one and reorder a partition; each request carries every message
    /// queued meanwhile, so that costs no throughput worth having. `send`
    /// waits for each acknowledgement, so it never had two in flight.
    ///
    /// Not `enable.idempotence`, which would also prevent the duplicates a
    /// retry can make (md_trades and the bar aggregator already drop those):
    /// some of its delivery failures are fatal to the producer, which then
    /// refuses every message until the process restarts.
    pub fn connect_pipelined(brokers: &str) -> Result<Self, BusError> {
        let inner = ClientConfig::new()
            .set("bootstrap.servers", brokers)
            .set("message.timeout.ms", "5000")
            .set("max.in.flight.requests.per.connection", "1")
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

    /// Queue `msg` on its topic without waiting for the broker, and return its
    /// [`Delivery`]: the broker's answer, to be awaited elsewhere. Messages
    /// queued one after another on one producer reach their partition in that
    /// order (with [`connect_pipelined`](Self::connect_pipelined), also across
    /// retries).
    ///
    /// `send` awaits each acknowledgement before the next message, which caps
    /// a caller at one message per round trip plus librdkafka's linger (about
    /// 5 ms). A market-data socket read that slowly falls behind the vendor and
    /// is dropped as a slow client (BACKLOG `F-36`). This returns as soon as
    /// the message is in librdkafka's queue, and waits only while that queue
    /// is full, up to the same deadline as `send`.
    pub async fn enqueue<M: BusMessage>(&self, msg: &M) -> Result<Delivery, BusError> {
        let payload = msg.encode_to_vec();
        let key = msg.partition_key();
        let mut record = FutureRecord::to(M::TOPIC).key(key).payload(&payload);
        let started = Instant::now();
        loop {
            match self.inner.send_result(record) {
                Ok(inner) => {
                    return Ok(Delivery {
                        topic: M::TOPIC,
                        inner,
                    })
                }
                Err((KafkaError::MessageProduction(RDKafkaErrorCode::QueueFull), back))
                    if started.elapsed() < SEND_TIMEOUT =>
                {
                    record = back;
                    TokioRuntime::delay_for(QUEUE_FULL_RETRY).await;
                }
                Err((source, _)) => {
                    return Err(BusError::Send {
                        topic: M::TOPIC,
                        source,
                    })
                }
            }
        }
    }
}

/// The broker's answer for one message queued by [`Producer::enqueue`].
pub struct Delivery {
    topic: &'static str,
    inner: DeliveryFuture,
}

impl Delivery {
    /// Wait for the broker: `Ok` once the message was accepted, the same
    /// meaning as [`Producer::send`]'s.
    pub async fn outcome(self) -> Result<(), BusError> {
        match self.inner.await {
            Ok(Ok(_)) => Ok(()),
            Ok(Err((source, _))) => Err(BusError::Send {
                topic: self.topic,
                source,
            }),
            // The producer was dropped with the message still queued.
            Err(_) => Err(BusError::Send {
                topic: self.topic,
                source: KafkaError::Canceled,
            }),
        }
    }
}
