//! Random-walk market generator: produce synthetic trades onto `md.trades.v1`
//! so the data spine (bar aggregator, Timescale writer, UI) can run end-to-end
//! with no vendor connection or recordings. Deterministic given `SYNTH_SEED`.
//!
//! Mock broker fills (for OMS/order-path testing) land with the OMS in phase 2;
//! phase 1 needs only the trade generator.

mod gen;

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use contracts::registry::Registry;
use rust_decimal::Decimal;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();

    let brokers = common::config::env_or("KAFKA_BROKERS", "localhost:9092");
    let seed = common::config::env_parse("SYNTH_SEED", 0x5EED_u64);
    let interval_ms = common::config::env_parse("SYNTH_INTERVAL_MS", 200_u64);
    // Base price in cents (default 100.00).
    let base = Decimal::new(common::config::env_parse("SYNTH_BASE_CENTS", 10_000_i64), 2);

    let registry = Registry::load_default()?;
    let instruments: Vec<String> = registry.iter().map(|inst| inst.id.clone()).collect();

    let producer = bus::Producer::connect(&brokers)?;
    let mut generator = gen::Generator::new(seed, instruments.clone(), base);
    let mut ticker = tokio::time::interval(Duration::from_millis(interval_ms));

    tracing::info!(
        instruments = instruments.len(),
        %brokers,
        seed,
        interval_ms,
        "synth producing trades to md.trades.v1"
    );

    loop {
        ticker.tick().await;
        for trade in generator.tick(now_unix_ns()) {
            if let Err(err) = producer.send(&trade).await {
                tracing::warn!(error = %err, "synth produce failed");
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
