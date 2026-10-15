//! `Producer::enqueue` against a real broker (BACKLOG `F-36`): every message
//! queued without waiting arrives, in the order queued, and far faster than
//! `send`'s one acknowledgement at a time.
//!
//! Ignored by default; run with `KAFKA_TEST_BROKERS` pointing at a throwaway
//! Redpanda or Kafka (it produces to `md.trades.v1` under an instrument id of
//! its own and reads it back):
//!
//! ```text
//! docker run -d --name rp -p 19092:19092 redpandadata/redpanda:v24.2.7 \
//!   redpanda start --mode=dev-container --smp=1 \
//!   --kafka-addr=PLAINTEXT://0.0.0.0:19092 \
//!   --advertise-kafka-addr=PLAINTEXT://127.0.0.1:19092
//! KAFKA_TEST_BROKERS=127.0.0.1:19092 cargo test -p bus --test pipeline_it -- --ignored --nocapture
//! ```

use std::time::{Duration, Instant};

use bus::{Consumer, Producer};
use contracts::proto::market::Trade;

const N: u64 = 5_000;

fn trade(instrument_id: &str, seq: u64) -> Trade {
    Trade {
        instrument_id: instrument_id.to_string(),
        source: 1,
        ts_event_ns: seq as i64,
        ts_recv_ns: seq as i64,
        price: "100.00".into(),
        size: "1".into(),
        seq,
        exchange: "V".into(),
        ..Default::default()
    }
}

/// Every `seq` of `instrument_id` read back, in partition order.
async fn read_back(brokers: &str, instrument_id: &str, want: usize) -> Vec<u64> {
    let group = format!("pipeline-it-{}", std::process::id());
    let consumer: Consumer<Trade> = Consumer::subscribe(brokers, &group).expect("subscribe");
    let mut seen = Vec::with_capacity(want);
    let deadline = Instant::now() + Duration::from_secs(60);
    while seen.len() < want && Instant::now() < deadline {
        let next = tokio::time::timeout(Duration::from_secs(10), consumer.recv()).await;
        match next {
            Ok(Ok(t)) if t.instrument_id == instrument_id => seen.push(t.seq),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    seen
}

#[tokio::test]
#[ignore = "requires KAFKA_TEST_BROKERS to a running Redpanda/Kafka"]
async fn queued_messages_all_arrive_in_order_and_faster_than_send() {
    let brokers = std::env::var("KAFKA_TEST_BROKERS").expect("KAFKA_TEST_BROKERS");
    let id = format!("ZZPIPE{}.US", std::process::id());

    let pipelined = Producer::connect_pipelined(&brokers).expect("connect");
    let started = Instant::now();
    let mut deliveries = Vec::with_capacity(N as usize);
    for seq in 1..=N {
        deliveries.push(pipelined.enqueue(&trade(&id, seq)).await.expect("enqueue"));
    }
    for d in deliveries {
        d.outcome().await.expect("delivered");
    }
    let queued = started.elapsed();

    // The same count one acknowledgement at a time, under another id.
    let serial = Producer::connect(&brokers).expect("connect");
    let serial_id = format!("{id}S");
    let started = Instant::now();
    for seq in 1..=N {
        serial.send(&trade(&serial_id, seq)).await.expect("send");
    }
    let sent = started.elapsed();
    println!("{N} trades: enqueue {queued:?}, send {sent:?}");

    let got = read_back(&brokers, &id, N as usize).await;
    assert_eq!(got.len() as u64, N, "every queued trade arrives");
    assert!(
        got.windows(2).all(|w| w[0] < w[1]),
        "queued trades arrive in the order queued"
    );
    // Not a benchmark, a guard: send pays a linger and a round trip per
    // message, enqueue one per batch. Measured locally: see F-36's record.
    assert!(
        queued * 5 < sent,
        "enqueue ({queued:?}) is not clearly faster than send ({sent:?})"
    );
}
