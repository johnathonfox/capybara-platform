//! The bar-aggregation task: consume `md.trades.v1`, fold trades into 1-minute
//! bars, and produce them onto `md.bars.1m.v1`. The aggregation itself is the
//! deterministic `marketdata::bars::Aggregator`; this module owns the bus wiring,
//! the wall-clock flush that closes a quiet instrument's bar once its minute
//! has fully elapsed, and the restart checkpoint (`checkpoint.rs`, #88).

use std::collections::HashSet;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use bus::{Consumer, Producer};
use contracts::proto::market::{Bar, Trade};
use marketdata::bars::{AggError, Aggregator};
use tokio::task::block_in_place;
use tracing::{debug, info, warn};

use crate::checkpoint::{self, Checkpoint};

/// Consumer group for the bar aggregator.
const GROUP: &str = "consolidator-bars";
/// How often to close bars whose minute has fully elapsed (live timeliness),
/// and to commit the checkpoint.
const FLUSH_INTERVAL: Duration = Duration::from_secs(10);
/// Backoff after a consume or produce error so a broker outage doesn't
/// hot-loop the task.
const CONSUME_RETRY: Duration = Duration::from_secs(1);
/// Broker metadata/offset calls made while recovering the checkpoint.
const BROKER_TIMEOUT: Duration = Duration::from_secs(10);
/// The per-tick high-watermark query that decides whether a partition is read
/// up to date.
const WATERMARK_TIMEOUT: Duration = Duration::from_secs(2);
/// Wait between recovery attempts while the broker is unreachable.
const RECOVER_RETRY: Duration = Duration::from_secs(5);

const M_BARS: &str = "consolidator_bars_produced_total";
const M_AGG_ERR: &str = "consolidator_agg_errors_total";
const M_ALREADY_EMITTED: &str = "consolidator_trades_already_emitted_total";
const M_DUPLICATE: &str = "consolidator_trades_duplicate_total";
const M_CONSUME_ERR: &str = "consolidator_consume_errors_total";
const M_PRODUCE_ERR: &str = "consolidator_produce_errors_total";
const M_COMMIT_ERR: &str = "consolidator_bar_commit_errors_total";

/// Run the trades → 1m-bars aggregation loop forever.
///
/// Broker calls that block (offset commits, watermark and committed-offset
/// queries) run under `block_in_place`, so a slow broker stalls this task, not
/// the runtime's other tasks.
pub async fn run(brokers: String) -> anyhow::Result<()> {
    describe_metrics();
    // Manual commits: the committed offset must trail the open bars (#88).
    let consumer: Consumer<Trade> =
        Consumer::subscribe_manual(&brokers, GROUP).context("subscribe")?;
    let producer = Producer::connect(&brokers).context("connect producer")?;
    let mut aggregator = Aggregator::new();
    let mut checkpoint = Checkpoint::default();
    recover(&consumer, &mut aggregator, &mut checkpoint).await;
    let mut flush = tokio::time::interval(FLUSH_INTERVAL);

    loop {
        tokio::select! {
            // Reading wins over flushing whenever a record is ready.
            biased;
            received = consumer.recv_positioned() => match received {
                Ok((trade, position)) => {
                    let id = trade.instrument_id.clone();
                    let before = aggregator.open_bucket(&id);
                    let result = aggregator.observe(&trade);
                    let after = aggregator.open_bucket(&id);
                    checkpoint.observe(&id, position, after.is_some() && after != before);
                    match result {
                        Ok(Some(bar)) => produce(&producer, bar).await,
                        Ok(None) => {}
                        Err(err @ AggError::AlreadyEmitted { .. }) => {
                            debug!(error = %err, "trade for an emitted minute dropped");
                            metrics::counter!(M_ALREADY_EMITTED).increment(1);
                        }
                        Err(err @ AggError::Duplicate { .. }) => {
                            // F-25: two feed-handlers pods during a rolling
                            // deploy, or a vendor resend.
                            debug!(error = %err, "trade already folded into its bar dropped");
                            metrics::counter!(M_DUPLICATE).increment(1);
                        }
                        Err(err) => {
                            debug!(error = %err, "trade not aggregated");
                            metrics::counter!(M_AGG_ERR).increment(1);
                        }
                    }
                }
                Err(err) => {
                    warn!(error = %err, "trade consume failed");
                    metrics::counter!(M_CONSUME_ERR).increment(1);
                    tokio::time::sleep(CONSUME_RETRY).await;
                }
            },
            _ = flush.tick() => {
                let current = read_up_to_date(&consumer, &checkpoint);
                let closed = aggregator.flush_elapsed_where(now_unix_ns(), |id| {
                    checkpoint.partition_of(id).is_some_and(|p| current.contains(&p))
                });
                for bar in closed {
                    checkpoint.bar_emitted(&bar.instrument_id);
                    produce(&producer, bar).await;
                }
                // F-25: a minute whose prints set no price closes with no bar;
                // its trades no longer hold the committed offset back either.
                checkpoint.retain_open(|id| aggregator.open_bucket(id).is_some());
                let commits = checkpoint.commits(aggregator.emitted());
                if let Err(err) = block_in_place(|| consumer.commit_partitions(&commits)) {
                    warn!(error = %err, "bar checkpoint commit failed");
                    metrics::counter!(M_COMMIT_ERR).increment(1);
                }
            }
        }
    }
}

/// Partitions holding an open bar that have been read up to the broker's
/// current high watermark. Only their bars may be closed by wall clock: on a
/// partition still behind — replaying after a restart, or lagging — the
/// minute's remaining trades may be unread, and closing it early would emit a
/// short bar and then refuse those trades. A partition whose watermark cannot
/// be fetched is treated as behind, which delays a bar rather than cutting it.
fn read_up_to_date(consumer: &Consumer<Trade>, checkpoint: &Checkpoint) -> HashSet<i32> {
    checkpoint
        .open_partitions()
        .into_iter()
        .filter(
            |&p| match block_in_place(|| consumer.high_watermark(p, WATERMARK_TIMEOUT)) {
                Ok(high) => checkpoint.next_offset(p).is_some_and(|read| read >= high),
                Err(err) => {
                    debug!(error = %err, partition = p, "high watermark unavailable; not flushing");
                    false
                }
            },
        )
        .collect()
}

/// Seed the aggregator with the watermarks the last process committed.
/// Retries until the broker answers: without them a restart could re-emit
/// partial minutes.
async fn recover(
    consumer: &Consumer<Trade>,
    aggregator: &mut Aggregator,
    checkpoint: &mut Checkpoint,
) {
    loop {
        match block_in_place(|| consumer.committed_partitions(BROKER_TIMEOUT)) {
            Ok(committed) => {
                let mut seeded = 0usize;
                for c in &committed {
                    for (id, bucket) in checkpoint::decode(&c.metadata) {
                        aggregator.seed_emitted(&id, bucket);
                        checkpoint.seed_partition(&id, c.partition);
                        seeded += 1;
                    }
                }
                info!(
                    partitions = committed.len(),
                    watermarks = seeded,
                    "bar checkpoint recovered"
                );
                return;
            }
            Err(err) => {
                warn!(error = %err, "bar checkpoint recovery failed; retrying");
                tokio::time::sleep(RECOVER_RETRY).await;
            }
        }
    }
}

/// Produce `bar`, retrying until the broker takes it. The minute is already
/// marked emitted — its later trades will be refused and the watermark
/// committed — so giving up here would lose the bar for good. Blocking the
/// loop is the right backpressure: nothing else can make progress without the
/// broker either.
async fn produce(producer: &Producer, bar: Bar) {
    loop {
        match producer.send(&bar).await {
            Ok(()) => {
                metrics::counter!(M_BARS).increment(1);
                return;
            }
            Err(err) => {
                warn!(error = %err, instrument = %bar.instrument_id, ts_open_ns = bar.ts_open_ns, "produce bar failed; retrying");
                metrics::counter!(M_PRODUCE_ERR).increment(1);
                tokio::time::sleep(CONSUME_RETRY).await;
            }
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
    metrics::describe_counter!(
        M_ALREADY_EMITTED,
        "trades dropped because their minute was already emitted (late after a flush, or replayed after a restart)"
    );
    metrics::describe_counter!(
        M_DUPLICATE,
        "trades dropped because the same print (exchange, seq) was already folded into its bar"
    );
    metrics::describe_counter!(M_CONSUME_ERR, "failures consuming md.trades.v1");
    metrics::describe_counter!(M_PRODUCE_ERR, "failures producing md.bars.1m.v1");
    metrics::describe_counter!(M_COMMIT_ERR, "failures committing the bar checkpoint");
}
