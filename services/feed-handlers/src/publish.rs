//! Queues the market-data stream's trades and corrections on the bus without
//! waiting for the broker, and counts each one's outcome as the broker answers
//! (BACKLOG `F-36`).
//!
//! The read loop used to `send` each print and wait for its acknowledgement
//! before taking the next: about 160 prints a second, one linger and one round
//! trip each (measured against Redpanda v24.2.7,
//! `crates/bus/tests/pipeline_it.rs`). The SIP tape of five equities averaged
//! about that through the closing hour of 2026-10-14. So the loop fell up to
//! three minutes behind Alpaca, which drops a client that slow (`407 slow
//! client`), and every print still waiting on Alpaca's side was lost.
//!
//! Now the read loop only queues (`Producer::enqueue`, on a producer with one
//! request in flight, so the order queued is the order a partition receives,
//! retries included). A task of
//! its own awaits the answers in that order and counts them. A broker that
//! stops answering therefore fills librdkafka's queue instead of stalling the
//! socket; once that queue is full, `enqueue` waits as `send` did.
//!
//! The counters keep their names and meanings: a print is counted produced
//! when the broker accepts it, and failed when it does not or cannot be queued.

use bus::{BusError, BusMessage, Delivery, Producer};
use tokio::sync::mpsc;
use tracing::warn;

pub(crate) const M_TRADES: &str = "feed_trades_produced_total";
pub(crate) const M_CORRECTIONS: &str = "feed_trade_corrections_produced_total";
pub(crate) const M_PRODUCE_ERR: &str = "feed_produce_errors_total";
pub(crate) const M_BACKFILL_TRADES: &str = "feed_backfill_trades_total";
pub(crate) const M_BACKFILL_ERRORS: &str = "feed_backfill_errors_total";

/// What a queued message is, which decides the counter its outcome lands in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A live print from the stream.
    Trade,
    /// A trade correction or cancel from the stream.
    Correction,
    /// A print fetched over REST to fill a disconnect window.
    Backfilled,
}

impl Kind {
    fn produced(self) -> &'static str {
        match self {
            Kind::Trade => M_TRADES,
            Kind::Correction => M_CORRECTIONS,
            Kind::Backfilled => M_BACKFILL_TRADES,
        }
    }

    fn failed(self) -> &'static str {
        match self {
            Kind::Trade | Kind::Correction => M_PRODUCE_ERR,
            Kind::Backfilled => M_BACKFILL_ERRORS,
        }
    }
}

struct Pending {
    delivery: Delivery,
    kind: Kind,
}

/// The stream's way onto the bus. One per stream task.
pub struct Publisher {
    producer: Producer,
    outcomes: mpsc::UnboundedSender<Pending>,
}

impl Publisher {
    /// Connect a pipelined producer and start the task that counts what the
    /// broker answers. Must be called inside a tokio runtime.
    pub fn connect(brokers: &str) -> Result<Self, BusError> {
        let producer = Producer::connect_pipelined(brokers)?;
        let (outcomes, pending) = mpsc::unbounded_channel();
        tokio::spawn(count_outcomes(pending));
        Ok(Self { producer, outcomes })
    }

    /// Queue `msg` without waiting for the broker; its outcome is counted
    /// under `kind` when the broker answers. `false` when it could not even
    /// be queued, which is counted and logged now.
    pub async fn publish<M: BusMessage>(&self, msg: &M, kind: Kind) -> bool {
        match self.producer.enqueue(msg).await {
            Ok(delivery) => {
                // The receiver lives as long as the runtime; were it gone, the
                // outcome would go uncounted, never the message unsent.
                let _ = self.outcomes.send(Pending { delivery, kind });
                true
            }
            Err(err) => {
                failed(kind, &err);
                false
            }
        }
    }
}

/// Await each queued message's answer, in the order queued, and count it.
async fn count_outcomes(mut pending: mpsc::UnboundedReceiver<Pending>) {
    while let Some(Pending { delivery, kind }) = pending.recv().await {
        match delivery.outcome().await {
            Ok(()) => metrics::counter!(kind.produced()).increment(1),
            Err(err) => failed(kind, &err),
        }
    }
}

fn failed(kind: Kind, err: &BusError) {
    warn!(error = %err, ?kind, "produce to the bus failed");
    metrics::counter!(kind.failed()).increment(1);
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use contracts::proto::market::Trade;

    use super::*;

    fn trade(seq: u64) -> Trade {
        Trade {
            instrument_id: "AAPL.US".into(),
            source: 1,
            ts_event_ns: seq as i64,
            price: "100.00".into(),
            size: "1".into(),
            seq,
            exchange: "V".into(),
            ..Default::default()
        }
    }

    /// The property `F-36` needs: the read loop never waits on the broker.
    /// Nothing listens at this address, so a `send` would wait out its 5 s
    /// deadline on every print; publishing queues and returns.
    #[tokio::test]
    async fn publishing_never_waits_for_the_broker() {
        let publisher = Publisher::connect("127.0.0.1:9").expect("connect");
        let started = Instant::now();
        let all = tokio::time::timeout(Duration::from_secs(2), async {
            for seq in 1..=1_000 {
                assert!(publisher.publish(&trade(seq), Kind::Trade).await);
            }
        })
        .await;
        assert!(
            all.is_ok(),
            "1,000 prints were not queued within 2 s of {:?}",
            started.elapsed()
        );
    }

    /// The counters are the ones the deploy's stream check and the paper-run
    /// status read (`check-trade-stream.sh`, `md-status.sh`): renaming one
    /// would read as a silent feed.
    #[test]
    fn each_kind_keeps_its_counters() {
        assert_eq!(Kind::Trade.produced(), "feed_trades_produced_total");
        assert_eq!(Kind::Trade.failed(), "feed_produce_errors_total");
        assert_eq!(
            Kind::Correction.produced(),
            "feed_trade_corrections_produced_total"
        );
        assert_eq!(Kind::Correction.failed(), "feed_produce_errors_total");
        assert_eq!(Kind::Backfilled.produced(), "feed_backfill_trades_total");
        assert_eq!(Kind::Backfilled.failed(), "feed_backfill_errors_total");
    }
}
