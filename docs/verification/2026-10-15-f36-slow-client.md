# `F-36`: live SIP bars were short because feed-handlers could not keep up, and Alpaca dropped it

**Date:** 2026-10-15, before the session. Diagnosis from the paper host's own
stored data for 2026-10-14. The fix is in `3e7e23a`, `8d0c210` and `4658b5b`.
The 2026-10-15 session was the live check; its result is below.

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

**Verdict: the fix held on the live stream.** Nothing fell behind and nothing
was dropped by Alpaca. The busiest hour's p99 receive lag was 1.65 s, against
152 s on the 14th. No stream silence occurred inside the regular session except
Alpaca's own outage, and the late-print rebuild repaired every minute that
needed it. Tonight's REST comparison (01:05Z) is the confirmation against
Alpaca.

**Read:** devbox-diagnostics `bars_day=2026-10-15`, runs
[38800153565](https://github.com/johnathonfox/capybara-platform/actions/runs/38800153565)
(feed-handlers) and
[38800485473](https://github.com/johnathonfox/capybara-platform/actions/runs/38800485473)
(consolidator, and each repaired minute's counts), at 20:13–20:16Z.
**Build:** the fix, `37ca7fb`, from before the open. Three later deploys
replaced the pods: main's `6fd1a70` during the outage, `ec981fd` at 18:13:57Z
and `262059f` at 18:24:56Z. None of them changes feed-handlers, the
consolidator, `bus` or `marketdata` (`git diff 37ca7fb 262059f` is empty
there).

**Alpaca's outage, 16:56:33–18:11:45Z.**
- No SIP print for any of the five symbols for 75 minutes.
- Alpaca's own latest trades sat at 16:56:33Z through 17:50Z, and the
  feed-handlers socket stayed up (its liveness probes kept answering;
  paper-run `md-status`). So this was the vendor, not the platform.
- Prints resumed at 18:11:45Z on the pod already running, 2 minutes before
  the 18:13:57Z deploy replaced it. A fresh pod had subscribed during the
  outage and received nothing either, so the restart was not what fixed it.
- The first print after it arrived 41 ms after its exchange time: Alpaca
  resumed at the present and did not replay.
- There was no reconnect, so nothing backfilled the window. Whether Alpaca's
  REST bars hold prints for it is for tonight's comparison to show.

### Receive lag, by UTC hour (`ts_recv_ns − ts_event_ns`)

| UTC hour | prints | p50 | p99 | max | 2026-10-14 p99 / max |
|---|---|---|---|---|---|
| 08–12 (pre-market) | 635,223 | 40–41 ms | 111–173 ms | 313 ms | — |
| 13 (open) | 962,763 | 45 ms | 1,275 ms | 2,208 ms | — |
| 14 | 872,847 | 43 ms | 165 ms | 642 ms | — |
| 15 | 568,311 | 42 ms | 224 ms | 4,853 ms | — |
| 16 | 303,540 | 42 ms | 342 ms | 1,060 ms | 6.5 s / 7.7 s |
| 17 | 0 (Alpaca's outage) | | | | 19.8 s / 22.1 s |
| 18 | 204,598 | 42 ms | 115 ms | 533 ms | 72.5 s / 75.8 s |
| 19 (15:00–16:00 ET) | 689,994 | 44 ms | **1,654 ms** | **4,122 ms** | **152 s / 175 s** |
| 20 (after the close) | 15,687 | 41 ms | 1,533 ms | 2,122 ms | 2.0 s / 3.3 s |

- The closing hour carried 25% more prints than the 14th's (689,994 against
  552,289). Its p99 was 92 times lower.
- p50 sat at 40–45 ms all day, against 107 ms to 1.5 s on the 14th.
- **Not in milliseconds yet:** p99 passed a second in the open and closing
  hours, the two busiest. Whether that second is ours or upstream is not
  visible in this data. It is far below what makes Alpaca drop a client.

### Stream silences over 2 s, 13:00–21:00Z

| from | to | seconds | first print's lag |
|---|---|---|---|
| 16:56:33.637 | 18:11:45.240 | 4,511.6 | 41 ms (Alpaca's outage) |
| 20:08:29.686 | 20:08:31.845 | 2.2 | 42 ms (after the close) |
| 20:11:52.612 | 20:11:54.759 | 2.2 | 41 ms (after the close) |

None of the 14th's 23 silences of 2–177 s has a counterpart. The two after the
close are the thin after-hours tape.

### Stored prints against the bars they folded

| Instrument | live bars | stored > folded | stored = folded | stored < folded |
|---|---|---|---|---|
| AAPL.US | 621 | 2 | 619 | 0 |
| MSFT.US | 600 | 2 | 598 | 0 |
| SOXL.US | 661 | 0 | 661 | 0 |
| SOXS.US | 661 | 0 | 661 | 0 |
| SPY.US | 636 | 0 | 636 | 0 |

The four minutes with prints beyond the bar are 04:00 and 04:04 ET, the start
of the pre-market. **The rebuild repaired every one.** Each bar's
`trade_count` now holds the late prints (emitted → now):

| Instrument | 08:00Z | 08:04Z |
|---|---|---|
| AAPL.US | +19 (1,549 → 1,568) | +9 (1,985 → 1,994) |
| MSFT.US | +38 (970 → 1,008) | +5 (1,665 → 1,670) |

This is the first live run of `corrections::rebuild_late`. On the 14th such
prints would have been refused by the aggregator and left out of storage's bar.

### Logs

- **feed-handlers**, the pod from 18:24:56Z on:
  - "REST gap backfill enabled" at start;
  - no reconnect, no `407`, no backfill line;
  - six trade corrections;
  - one "unparseable/malformed frames in batch" (2 frames) at 20:09:19Z,
    after the close.
- **The earlier pods' logs**, from the open to 18:24Z, went with them when the
  deploys replaced them. The stored data shows no unexplained gap, and no
  burst of late prints that a reconnect's backfill would leave: the day's
  largest lag is 4.9 s.
- **consolidator**, from 18:24:57Z on:
  - no "bars rebuilt from prints that arrived after their minute closed"
    line, since the four rebuilds came before this pod;
  - two "trade correction applied to md_trades but its bar was not rebuilt"
    warnings (`trades_not_all_stored`), for MSFT's 19:42 and 19:43Z minutes.
    1,281 and 1,198 of 1,284 and 1,200 prints were stored at the time. Both
    minutes now store as many as they folded. Whether the next flush's
    correction pass rebuilt them is not shown here; tonight's comparison
    covers those minutes.

**Still to come:** tonight's REST comparison of the 15th's live minutes. Its
expected misses are the 75-minute outage, if Alpaca's REST holds prints for it,
and the MSFT correction minutes above.
