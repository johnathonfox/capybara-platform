# `F-36`: live SIP bars were short because feed-handlers could not keep up, and Alpaca dropped it

**Date:** 2026-10-15, before the session. Diagnosis from the paper host's own
stored data for 2026-10-14. The fix is in `3e7e23a`, `8d0c210` and `4658b5b`.
Today's session is the live check; its result is added below.

No order was sent.

## What `F-36` was

The first nightly comparison (`docs/verification/2026-10-14-f25-live-sip-bars.md`):
- 158 of 2,158 live SIP minutes differed from Alpaca's REST bars.
- Every logged example was short of prints.
- The same minutes led all five equities.

Three candidate causes were open:
1. prints arriving after their minute closed;
2. a reconnect's backfill landing late;
3. a restart losing prints.

## Diagnosis (devbox-diagnostics `bars_day=2026-10-14`, read-only SQL)

### 1. md_trades holds exactly what the bars folded: the prints never arrived

For each consolidator-built SIP bar of the day, this compares the volume
prints md_trades holds for its minute (counted as `corrections.rs` counts
them) with the bar's `emitted_trade_count`. Run
[38677956140](https://github.com/johnathonfox/capybara-platform/actions/runs/38677956140).

| Instrument | live bars | stored > folded | stored = folded | stored < folded |
|---|---|---|---|---|
| AAPL.US | 425 | 0 | 425 | 0 |
| MSFT.US | 398 | 0 | 398 | 0 |
| SOXL.US | 447 | 0 | 447 | 0 |
| SOXS.US | 447 | 0 | 447 | 0 |
| SPY.US | 441 | 0 | 441 | 0 |

Not one print reached md_trades without reaching its bar. So no print arrived
late and was refused: causes 1 and 2 did not happen. The prints the bars lack
never reached the bus at all.

### 2. feed-handlers fell minutes behind the stream, then the stream jumped forward

The receive lag of the stored SIP prints, `ts_recv_ns − ts_event_ns`, is
stamped when feed-handlers decodes a frame. Run
[38678074907](https://github.com/johnathonfox/capybara-platform/actions/runs/38678074907).

| UTC hour | prints | p50 | p99 | max |
|---|---|---|---|---|
| 16 | 224,156 | 204 ms | 6.5 s | 7.7 s |
| 17 | 374,962 | 138 ms | 19.8 s | 22.1 s |
| 18 | 349,273 | 107 ms | 72.5 s | 75.8 s |
| 19 (15:00–16:00 ET) | 552,289 | 1.5 s | **152 s** | **175 s** |
| 20 (after the close) | 55,626 | 42 ms | 2.0 s | 3.3 s |

There were 23 stream-wide silences inside the regular session: gaps of over
2 s in the exchange time of all five equities' stored prints together, while
AAPL and SPY each trade several times a second. For example:
- 16:32:19–16:32:25 (5.3 s);
- 17:22:41–17:22:45 (3.8 s);
- 17:48:09–17:48:15 (6.1 s);
- 18:02:04–18:03:18 (74 s);
- 19:30:54–19:33:51 (177 s);
- 19:59:00–20:00:51 (111 s).

They include every minute the nightly comparison logged. **The first print
after every silence arrived fresh, at 37–57 ms lag**, so the stream did not
resume where it stopped: it jumped to the present.

### 3. Why

- **feed-handlers produced one print at a time and awaited each
  acknowledgement** (`bus::Producer::send`). That costs librdkafka's linger
  plus a round trip per print.
- **Measured against Redpanda v24.2.7** (the paper host's version):
  - 5,000 prints took 30.9 s, which is **161 a second**;
  - the closing hour carried 552,289 prints, which is **153 a second on
    average**.
- So feed-handlers ran at its ceiling all hour, and fell behind on every
  burst.
- **Alpaca's stream documents `407 slow client`:** "You may receive this if you
  are too slow to process the messages sent by the server. Please note that
  this is not guaranteed to arrive before you are disconnected"
  (docs.alpaca.markets, streaming market data, Errors).
- **On the reconnect, nothing fetched the missed prints:** `BACKFILL_ENABLED`
  was unset on every host. Every print still queued for the dropped client was
  lost, and the new session started at the present, which is the fresh lag
  after each silence.
- The silence lengths match the lag at the time: 177 s against a 175 s maximum.

The 14th's feed-handlers logs went with its pods, so the 407s themselves are
not on record. The lag, the silences and the fresh resumption are; today's
logs will show reconnects, if any remain.

## The fix

1. **Throughput (`3e7e23a`).**
   - `Producer::enqueue` puts a message in librdkafka's queue and returns its
     delivery future, waiting only while that queue is full.
   - `Producer::connect_pipelined` keeps one request in flight per connection,
     so a retry cannot reorder a partition.
   - feed-handlers' `publish::Publisher` queues live trades, corrections and
     backfilled prints, and counts each outcome in a task of its own, under the
     same counters. Reading the socket never waits on the broker.
   - Measured: 5,000 prints in **28 ms** through `enqueue`, against 31 s
     through `send`, in order (`crates/bus/tests/pipeline_it.rs`).
   - A unit test queues 1,000 prints against an address with no broker in
     under 2 s. Awaiting `send` fails it.
2. **Recovery (`8d0c210`).** The devbox overlay sets `BACKFILL_ENABLED=true`.
   A reconnect then fetches the window since the newest print seen over REST,
   before the new session's first frame.
3. **Repair (`4658b5b`).**
   - A backfilled print whose minute had already closed is refused by the
     aggregator, but stored. Every trade and bar flush now rebuilds a
     consolidator bar whose minute holds more delivered prints than it was
     emitted from (`corrections::rebuild_late`).
   - Five new tests; dropping either guard fails them.

Not covered: a feed-handlers restart starts with no gap tracker, so nothing
fetches what the old pod missed. The rolling update overlaps the two pods (on
2026-10-15 the new pod was subscribed 0.4 s after starting), and the
aggregator dedupes the overlap.

## Live check (2026-10-15 session)

To be added:
- `bars_day=2026-10-15`: receive lag by hour, stream silences, stored against
  folded;
- feed-handlers' reconnect and backfill log lines;
- the nightly comparison of the 15th's live minutes.
