//! The bar-aggregation task: consume `md.trades.v1`, fold trades into 1-minute
//! bars, and produce them onto `md.bars.1m.v1`. The aggregation itself is the
//! deterministic `marketdata::bars::Aggregator`; this module owns the bus wiring
//! and the wall-clock flush that closes a quiet instrument's bar once its minute
//! has fully elapsed.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use bus::{Consumer, Producer};
use contracts::proto::market::{Bar, Trade};
use marketdata::bars::Aggregator;
use tracing::{debug, warn};

/// Consumer group for the bar aggregator.
const GROUP: &str = "consolidator-bars";
/// How often to close bars whose minute has fully elapsed (live timeliness).
const FLUSH_INTERVAL: Duration = Duration::from_secs(10);
/// Backoff after a consume error so a broker outage doesn't hot-loop the task.
const CONSUME_RETRY: Duration = Duration::from_secs(1);

const M_BARS: &str = "consolidator_bars_produced_total";
const M_AGG_ERR: &str = "consolidator_agg_errors_total";
const M_CONSUME_ERR: &str = "consolidator_consume_errors_total";
const M_PRODUCE_ERR: &str = "consolidator_produce_errors_total";

/// Run the trades → 1m-bars aggregation loop forever.
pub async fn run(brokers: String) -> anyhow::Result<()> {
    describe_metrics();
    let consumer: Consumer<Trade> = Consumer::subscribe(&brokers, GROUP).context("subscribe")?;
    let producer = Producer::connect(&brokers).context("connect producer")?;
    let mut aggregator = Aggregator::new();
    let mut flush = tokio::time::interval(FLUSH_INTERVAL);

    loop {
        tokio::select! {
            received = consumer.recv() => match received {
                Ok(trade) => match aggregator.observe(&trade) {
                    Ok(Some(bar)) => produce(&producer, bar).await,
                    Ok(None) => {}
                    Err(err) => {
                        debug!(error = %err, "trade not aggregated");
                        metrics::counter!(M_AGG_ERR).increment(1);
                    }
                },
                Err(err) => {
                    warn!(error = %err, "trade consume failed");
                    metrics::counter!(M_CONSUME_ERR).increment(1);
                    tokio::time::sleep(CONSUME_RETRY).await;
                }
            },
            _ = flush.tick() => {
                for bar in aggregator.flush_elapsed(now_unix_ns()) {
                    produce(&producer, bar).await;
                }
            }
        }
    }
}

async fn produce(producer: &Producer, bar: Bar) {
    match producer.send(&bar).await {
        Ok(()) => metrics::counter!(M_BARS).increment(1),
        Err(err) => {
            warn!(error = %err, "produce bar failed");
            metrics::counter!(M_PRODUCE_ERR).increment(1);
        }
    }
}

fn now_unix_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or_default()
}

fn describe_metrics() {
    metrics::describe_counter!(M_BARS, "1-minute bars produced to md.bars.1m.v1");
    metrics::describe_counter!(
        M_AGG_ERR,
        "trades that could not be aggregated (late/malformed)"
    );
    metrics::describe_counter!(M_CONSUME_ERR, "failures consuming md.trades.v1");
    metrics::describe_counter!(M_PRODUCE_ERR, "failures producing md.bars.1m.v1");
}
