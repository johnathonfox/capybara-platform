//! The OMS consume loop: `broker.order_updates.v1` → state machine → Postgres →
//! `oms.order_events.v1`. Manual-commit, at-least-once (mirrors
//! `consolidator::persist::run_loop`): the DB transaction is the durable record
//! and the dedup point; the Kafka offset is committed only after processing, so
//! a crash reprocesses and the ledger dedups.

use std::time::Duration;

use bus::{BusError, Consumer, Producer};
use contracts::proto::broker::BrokerOrderUpdate;
use sqlx::PgPool;
use tracing::warn;

use crate::oms::db::{self, Processed};

/// Consumer group for the OMS projection. Its own group so it reads the full
/// broker-update stream independently of any other consumer.
const GROUP: &str = "oms-order-state";
/// Backoff after a consume error so a broker blip doesn't hot-loop.
const CONSUME_RETRY: Duration = Duration::from_secs(1);
/// Backoff before retrying a failed DB transaction (retried, never dropped).
const DB_RETRY: Duration = Duration::from_secs(1);

fn describe_metrics() {
    metrics::describe_counter!(
        "oms_transitions_total",
        "order lifecycle transitions emitted to oms.order_events.v1"
    );
    metrics::describe_counter!(
        "oms_duplicates_skipped_total",
        "broker updates skipped as already-processed (idempotency ledger hit)"
    );
    metrics::describe_counter!(
        "oms_informational_skipped_total",
        "broker updates recorded but not a lifecycle transition"
    );
    metrics::describe_counter!("oms_consume_errors_total", "bus consume failures");
    metrics::describe_counter!("oms_db_errors_total", "DB transaction failures (retried)");
    metrics::describe_counter!(
        "oms_decimal_parse_errors_total",
        "non-empty money fields that failed to parse (should never happen; upstream bug)"
    );
    metrics::describe_counter!(
        "oms_produce_errors_total",
        "order events that failed to produce (DB record still durable)"
    );
    metrics::describe_counter!("oms_commit_errors_total", "offset commit failures");
}

/// Run the OMS consume loop forever. Only returns on an unrecoverable setup
/// error (consumer/producer construction).
pub async fn run(brokers: String, pool: PgPool) -> Result<(), BusError> {
    describe_metrics();
    let consumer: Consumer<BrokerOrderUpdate> = Consumer::subscribe_manual(&brokers, GROUP)?;
    let producer = Producer::connect(&brokers)?;
    tracing::info!(group = GROUP, "OMS consume loop started");

    loop {
        match consumer.recv().await {
            Ok(update) => handle(&pool, &producer, &consumer, &update).await,
            Err(err) => {
                warn!(error = %err, "oms consume failed");
                metrics::counter!("oms_consume_errors_total").increment(1);
                tokio::time::sleep(CONSUME_RETRY).await;
            }
        }
    }
}

/// Process one update: persist-in-tx (unbounded retry so the offset never
/// advances past an unprocessed message), produce the resulting event if any,
/// then commit the offset.
async fn handle(
    pool: &PgPool,
    producer: &Producer,
    consumer: &Consumer<BrokerOrderUpdate>,
    update: &BrokerOrderUpdate,
) {
    let processed = loop {
        match db::process(pool, update).await {
            Ok(p) => break p,
            Err(err) => {
                warn!(error = %err, "oms db transaction failed; retrying");
                metrics::counter!("oms_db_errors_total").increment(1);
                tokio::time::sleep(DB_RETRY).await;
            }
        }
    };

    match processed {
        Processed::Duplicate => {
            metrics::counter!("oms_duplicates_skipped_total").increment(1);
        }
        Processed::NoChange => {
            metrics::counter!("oms_informational_skipped_total").increment(1);
        }
        Processed::Emit(event) => match producer.send(&*event).await {
            Ok(()) => {
                metrics::counter!("oms_transitions_total").increment(1);
            }
            Err(err) => {
                // The transaction already committed — oms_orders/oms_order_events
                // are the durable record — so a produce failure loses only the
                // best-effort wire notification, recoverable by reconcile (E).
                warn!(error = %err, "oms produce order event failed");
                metrics::counter!("oms_produce_errors_total").increment(1);
            }
        },
    }

    if let Err(err) = consumer.commit() {
        warn!(error = %err, "oms offset commit failed");
        metrics::counter!("oms_commit_errors_total").increment(1);
    }
}
