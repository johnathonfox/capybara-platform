//! Durable market-data sink loops. One loop per topic, each on its own consumer
//! group, micro-batching rows and committing Kafka offsets only after a
//! successful flush (at-least-once; duplicates absorbed by ON CONFLICT).

use std::time::Duration;

use bus::{BusError, BusMessage, Consumer};
use contracts::proto::market::{Bar, CryptoMid, Quote, Trade};
use marketdata::decimal::MoneyError;
use sqlx::PgPool;
use tokio::time::{interval, MissedTickBehavior};
use tracing::warn;

use crate::insert;
use crate::rows;

/// Backoff after a consume error so a broker blip doesn't hot-loop.
const CONSUME_RETRY: Duration = Duration::from_secs(1);
/// Backoff before retrying a failed DB flush (the batch is retried, never dropped).
const DB_RETRY: Duration = Duration::from_secs(1);

/// Micro-batch sizing: flush at `max_rows` buffered or every `flush_interval`.
#[derive(Clone, Copy)]
pub struct BatchConfig {
    pub max_rows: usize,
    pub flush_interval: Duration,
}

impl BatchConfig {
    pub fn from_env() -> Self {
        Self {
            max_rows: common::config::env_parse("TIMESCALE_BATCH_MAX_ROWS", 500),
            flush_interval: Duration::from_millis(common::config::env_parse(
                "TIMESCALE_FLUSH_INTERVAL_MS",
                1000,
            )),
        }
    }
}

/// Ties a bus message type to its table, consumer group, row type, mapping, and
/// insert. Crate-private so `async fn` in the trait raises no exported-API lint.
pub(crate) trait Persistable: BusMessage {
    type Row: Send;
    const TABLE: &'static str;
    const GROUP: &'static str;

    fn to_row(&self) -> Result<Self::Row, MoneyError>;
    fn insert(
        pool: &PgPool,
        rows: &[Self::Row],
    ) -> impl std::future::Future<Output = Result<u64, sqlx::Error>> + Send;
}

impl Persistable for Trade {
    type Row = rows::TradeRow;
    const TABLE: &'static str = "md_trades";
    const GROUP: &'static str = "timescale-writer-trades";
    fn to_row(&self) -> Result<Self::Row, MoneyError> {
        rows::trade_row(self)
    }
    async fn insert(pool: &PgPool, r: &[Self::Row]) -> Result<u64, sqlx::Error> {
        insert::insert_trades(pool, r).await
    }
}

impl Persistable for Quote {
    type Row = rows::QuoteRow;
    const TABLE: &'static str = "md_quotes";
    const GROUP: &'static str = "timescale-writer-quotes";
    fn to_row(&self) -> Result<Self::Row, MoneyError> {
        rows::quote_row(self)
    }
    async fn insert(pool: &PgPool, r: &[Self::Row]) -> Result<u64, sqlx::Error> {
        insert::insert_quotes(pool, r).await
    }
}

impl Persistable for Bar {
    type Row = rows::BarRow;
    const TABLE: &'static str = "md_bars_1m";
    const GROUP: &'static str = "timescale-writer-bars";
    fn to_row(&self) -> Result<Self::Row, MoneyError> {
        rows::bar_row(self)
    }
    async fn insert(pool: &PgPool, r: &[Self::Row]) -> Result<u64, sqlx::Error> {
        insert::insert_bars(pool, r).await
    }
}

impl Persistable for CryptoMid {
    type Row = rows::CryptoMidRow;
    const TABLE: &'static str = "md_crypto_mid";
    const GROUP: &'static str = "timescale-writer-crypto-mid";
    fn to_row(&self) -> Result<Self::Row, MoneyError> {
        rows::crypto_mid_row(self)
    }
    async fn insert(pool: &PgPool, r: &[Self::Row]) -> Result<u64, sqlx::Error> {
        insert::insert_crypto_mid(pool, r).await
    }
}

/// Describe the sink metrics once at startup.
fn describe_metrics() {
    metrics::describe_counter!(
        "timescale_rows_written_total",
        "rows inserted into a hypertable"
    );
    metrics::describe_counter!(
        "timescale_insert_errors_total",
        "row-map or insert failures"
    );
    metrics::describe_counter!("timescale_batch_flush_total", "hypertable batch flushes");
    metrics::describe_counter!(
        "timescale_consume_errors_total",
        "bus consume failures in the sink"
    );
    metrics::describe_counter!(
        "timescale_commit_errors_total",
        "offset commit failures after a durable flush"
    );
}

/// Flush the buffer with unbounded retry (never drop, never advance the offset
/// past unwritten rows), then commit offsets.
async fn flush<P: Persistable>(pool: &PgPool, consumer: &Consumer<P>, buf: &mut Vec<P::Row>) {
    loop {
        match P::insert(pool, buf).await {
            Ok(written) => {
                metrics::counter!("timescale_rows_written_total", "table" => P::TABLE)
                    .increment(written);
                metrics::counter!("timescale_batch_flush_total", "table" => P::TABLE).increment(1);
                if let Err(err) = consumer.commit() {
                    warn!(table = P::TABLE, error = %err, "offset commit failed");
                    metrics::counter!("timescale_commit_errors_total", "table" => P::TABLE)
                        .increment(1);
                }
                buf.clear();
                return;
            }
            Err(err) => {
                warn!(table = P::TABLE, error = %err, "insert failed; retrying batch");
                metrics::counter!("timescale_insert_errors_total", "table" => P::TABLE)
                    .increment(1);
                tokio::time::sleep(DB_RETRY).await;
            }
        }
    }
}

/// Run one topic's sink loop forever.
async fn run_loop<P: Persistable>(
    brokers: String,
    pool: PgPool,
    cfg: BatchConfig,
) -> Result<(), BusError> {
    let consumer: Consumer<P> = Consumer::subscribe_manual(&brokers, P::GROUP)?;
    let mut buf: Vec<P::Row> = Vec::with_capacity(cfg.max_rows);
    let mut tick = interval(cfg.flush_interval);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            received = consumer.recv() => match received {
                Ok(msg) => match msg.to_row() {
                    Ok(row) => {
                        buf.push(row);
                        if buf.len() >= cfg.max_rows {
                            flush::<P>(&pool, &consumer, &mut buf).await;
                        }
                    }
                    Err(err) => {
                        warn!(table = P::TABLE, error = %err, "row map failed; skipping");
                        metrics::counter!("timescale_insert_errors_total", "table" => P::TABLE)
                            .increment(1);
                    }
                },
                Err(err) => {
                    warn!(table = P::TABLE, error = %err, "consume failed");
                    metrics::counter!("timescale_consume_errors_total", "table" => P::TABLE)
                        .increment(1);
                    tokio::time::sleep(CONSUME_RETRY).await;
                }
            },
            _ = tick.tick() => {
                if !buf.is_empty() {
                    flush::<P>(&pool, &consumer, &mut buf).await;
                }
            }
        }
    }
}

fn spawn_one<P: Persistable + 'static>(brokers: &str, pool: PgPool, cfg: BatchConfig) {
    let brokers = brokers.to_string();
    tokio::spawn(async move {
        if let Err(err) = run_loop::<P>(brokers, pool, cfg).await {
            tracing::error!(table = P::TABLE, error = %err, "persist loop exited");
        }
    });
}

/// Spawn a persist loop per market-data topic.
pub fn spawn_all(brokers: &str, pool: PgPool, cfg: BatchConfig) {
    describe_metrics();
    spawn_one::<Trade>(brokers, pool.clone(), cfg);
    spawn_one::<Quote>(brokers, pool.clone(), cfg);
    spawn_one::<Bar>(brokers, pool.clone(), cfg);
    spawn_one::<CryptoMid>(brokers, pool, cfg);
}
