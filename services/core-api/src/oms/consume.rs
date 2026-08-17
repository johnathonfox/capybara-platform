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
use crate::submit::protect::{self, ProtectDeps};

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
///
/// `protect` is the R-BL9 fill trigger. `None` (no submission arm, no broker
/// creds) keeps this loop exactly what it has always been — broker truth in,
/// projection and events out, no outbound broker call.
pub async fn run(
    brokers: String,
    pool: PgPool,
    protect: Option<ProtectDeps>,
) -> Result<(), BusError> {
    describe_metrics();
    protect::describe_metrics();
    let consumer: Consumer<BrokerOrderUpdate> = Consumer::subscribe_manual(&brokers, GROUP)?;
    let producer = Producer::connect(&brokers)?;
    tracing::info!(
        group = GROUP,
        fill_trigger = protect.is_some(),
        "OMS consume loop started"
    );

    loop {
        match consumer.recv().await {
            Ok(update) => {
                // Held across the WHOLE unit, not just the protective submit:
                // `handle` persists in a transaction, produces the resulting
                // event, commits the offset, and only then arms protection.
                // Exiting between any two of those is the ambiguity — most
                // sharply between "a fill was recorded" and "the position it
                // opened is guarded", which is principle 6 with a gap in it.
                //
                // The loop deliberately does NOT stop on `is_stopping`: a fill
                // arriving mid-drain is broker truth, and recording it plus
                // arming its protection is worth more than finishing the drain
                // a second sooner. The drain is bounded, so a busy stream costs
                // a logged timeout rather than a hang.
                let _critical = common::shutdown::critical().await;
                handle(&pool, &producer, &consumer, protect.as_ref(), &update).await
            }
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
    protect: Option<&ProtectDeps>,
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
        Processed::Emit(event) => {
            let order_id = event.order_id.clone();
            match producer.send(&*event).await {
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
            }

            // R-BL9 fill trigger. Only a lifecycle transition can settle an
            // entry, so `Emit` is the only branch that can need protection --
            // `Duplicate` was already handled when it first arrived, and
            // `NoChange` means nothing moved.
            //
            // Deliberately awaited inline rather than spawned: this is the one
            // thing that must happen before we move on, it gives the broker
            // call natural backpressure at single-operator volume, and a
            // spawned task would be lost on shutdown with no ordering
            // guarantee. It runs BEFORE the offset commit so a crash here
            // reprocesses; that reprocess dedups to `Duplicate` and will NOT
            // re-trigger, which is exactly why the sweep exists as the backstop.
            //
            // `ensure_protected` contains its own failures, so a broker outage
            // slows this loop by one paced call and never stalls it.
            if let Some(deps) = protect {
                protect::ensure_protected(deps, &order_id).await;
            }
        }
    }

    if let Err(err) = consumer.commit() {
        warn!(error = %err, "oms offset commit failed");
        metrics::counter!("oms_commit_errors_total").increment(1);
    }
}
