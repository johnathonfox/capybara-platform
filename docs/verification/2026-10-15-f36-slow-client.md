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

## REST comparison (gap-stats, 2026-10-16 00:40Z)

**Verdict: the 15th is better than the 14th but not equal to Alpaca.** On the
15th, 11–16 minutes per equity are still short of prints, against 31–34 on the
14th. That is about 2% of the day's live minutes, against about 6%. Every
short minute has one of two causes, and neither is the slow-client disconnect
fixed here:

- **A deploy's pod handover.** Each deploy loses a few prints in a fraction of
  a second.
- **Frames Alpaca never delivered.** Whole runs of consecutive prints vanish
  in bursts: at the open, in the closing ten minutes, and while the stream
  runs a second or more behind.

`F-36` stays open; the repair is the operator's decision (below).

**Read:**
- the gap-stats run's backfill log: devbox-diagnostics
  [38833361209](https://github.com/johnathonfox/capybara-platform/actions/runs/38833361209),
  image `25d2074`;
- deploy times: `ci.yml` runs on `main` and `devbox/web-ui-redesign`, the
  `deploy-devbox` job's "Apply" and "Wait for rollout" steps;
- each probed minute print by print, diffed by exchange and trade id. Alpaca's
  side came from paper-run `md-prints`, which reads Alpaca's REST trades
  (runs 38834125145 and 38835207299). Ours came from devbox-diagnostics
  `prints`, which reads md_trades (runs 38834111515 and 38835207546).

### The tally

The comparison resumed a day before the newest backfill-written minute, so it
covers the 14th and the 15th together. The minutes list (complete; fewer than
the 120 it can hold) splits them by date.

| Instrument | compared | matched | differed | short | long | price only | stored as bar | 10-14 | 10-15 |
|---|---|---|---|---|---|---|---|---|---|
| AAPL.US | 1,230 | 1,185 | 45 | 43 | 2 | 0 | 45 | 32 | 13 |
| MSFT.US | 1,132 | 1,087 | 45 | 44 | 1 | 0 | 45 | 32 | 13 |
| SOXL.US | 1,333 | 1,283 | 50 | 50 | 0 | 0 | 50 | 34 | 16 |
| SOXS.US | 1,333 | 1,288 | 45 | 43 | 1 | 1 | 45 | 34 | 11 |
| SPY.US | 1,280 | 1,235 | 45 | 45 | 0 | 0 | 45 | 31 | 14 |

- `live_only` 0 everywhere, and `stored_beyond_bar` 0: no differing minute has
  prints in md_trades that its bar missed. The late-print rebuild left nothing
  behind.
- **The expected misses did not appear.**
  - MSFT's two correction minutes, 19:42 and 19:43Z, are not listed, so they
    equal Alpaca's.
  - Nor are the four pre-market minutes the rebuild repaired (08:00 and 08:04Z,
    AAPL and MSFT).
  - Alpaca's outage, 16:56–18:11Z, has no live bars, so it cannot count as
    differed. Nor does Alpaca's REST hold bars for it. The run wrote 0 SIP
    bars over a window from 10-13 19:57Z. Any REST minute with no stored row
    would have been inserted, so Alpaca's own bars have the same 75-minute
    gap.
- AAPL's and MSFT's logged examples show one long minute each, both the 14th's
  (17:19Z). Every 15th minute probed below is short.

### The 15th's minutes, by cause

The 15th's minutes, split by cause:

| Minute (UTC) | Equities | Cause |
|---|---|---|
| 12:57 | SOXL | deploy `b56def3` (applied 12:57:32) |
| 13:06 | AAPL, SPY, SOXL | deploy `d2ae466` (13:06:39) |
| 13:30 | all five | lost frames: the open |
| 13:39, 13:46 | all five | lost frames |
| 14:11 | all five | deploy `b8fb731` (14:11:30) |
| 14:34 | all five | deploy `9951d05` (14:34:20) |
| 15:02 | all five | deploy `80c33ea` (15:02:25) |
| 16:35 | SOXL, MSFT | lost frames |
| 18:13 | all five | deploy `ec981fd` (18:13:50) |
| 18:24 | AAPL, SPY, SOXL, MSFT | deploy `262059f` (18:24:49) |
| 19:50, 19:55, 19:59 | all five | lost frames: the closing ten minutes |
| 20:00 | all five | lost frames: the closing cross |
| 21:13 | SPY, SOXL | deploy `25d2074` (21:13:34) |

Every deploy of the day appears in at least one equity's list, except main's
`6fd1a70` at 17:08:51, which fell inside Alpaca's outage with no prints to
lose. The handover lasts a fraction of a second, which a thinner symbol can
pass without a print.

### The probed minutes, print by print

Every stored print in all ten minutes is one of Alpaca's REST trades, matched
by exchange and trade id ("stored, not in REST" is 0 in each). So the bars are
short only by prints that never arrived.

| Minute | REST trades | missing | missing volume (of the minute) | longest receive lag that minute |
|---|---|---|---|---|
| SOXS 13:30 | 13,698 | 2,202 (16.1%) | 329,379 (10.8%) | 2,208 ms |
| SOXS 13:39 | 5,543 | 142 (2.6%) | 25,663 (3.3%) | 1,116 ms |
| SOXS 13:46 | 5,288 | 95 (1.8%) | 12,525 (1.4%) | 1,521 ms |
| SOXS 14:34 (deploy) | 974 | 5 | 155 (0.1%) | 188 ms |
| SOXL 16:35 | 2,635 | 10 | 583 (0.2%) | 1,060 ms |
| SOXS 18:13 (deploy) | 575 | 3 | 111 (0.1%) | 51 ms |
| SOXS 19:50 | 2,026 | 127 (6.3%) | 21,013 (5.2%) | 1,673 ms |
| SOXS 19:55 | 2,591 | 115 (4.4%) | 21,421 (4.8%) | 2,192 ms |
| SOXS 19:59 | 2,305 | 482 (20.9%) | 140,849 (23.1%) | 4,018 ms |
| SOXS 20:00 | 220 | 4 | 114,060 (80.7%) | 616 ms |

- **Deploy minutes lose a handful of prints, inside the rollout.**
  - 14:34: 5 prints, from 14:34:26.88 to 14:34:27.08. The rollout ran 14:34:22–30.
  - 18:13: 3 prints, from 18:13:57.60 to 18:13:57.86. The rollout ran 18:13:52–14:01.
  - Lag stayed under 55 ms, so this is the gap between the old pod's last print
    and the new pod's subscription.
  - feed-handlers rolls with a surge pod but has no `preStop` delay, and its
    readiness (the shared `/readyz`: boot gate and clock) says nothing of the
    subscription. A new pod also starts with no
    gap tracker, so nothing backfills (the "Not covered" restart case in BACKLOG).
- **The rest are runs of consecutive prints**, in Alpaca's time order, of
  2–282 prints each: whole frames.
  - 19:59 lost 35 runs between :36 and :59, while the stream ran 1.5–4.0 s behind.
  - 20:00 lost the closing cross itself. NYSE Arca's 56,978-share print with
    condition `6` is a bar print; its `M` twin is not. That is 81% of the
    minute's volume.
  - Most runs fall in seconds when receive lag was above a second, but not all.
    At the open the lag was back to 40–97 ms by 13:30:07, yet runs went on to
    13:30:10.8, one of them 282 prints in 80 ms. A burst loses frames even when
    the stream keeps up.
- **Not lost inside feed-handlers.** Its publish path waits instead of
  dropping, and logs and counts any produce failure; the SDK errors on a frame
  it cannot parse, which forces a reconnect. The pod that streamed 18:24–21:13Z
  logged none of these, and no reconnect (Live check above). So the evening
  minutes' prints never reached its socket reader. The morning pods' logs went
  with them, but those minutes carry the same signature.
- **Where Alpaca drops them is not visible from here.** Its documentation says
  only that the server buffers outgoing messages and that a slow client may be
  disconnected when its buffer is full.

### What it means

Pipelined produce removed the disconnects and the multi-minute silences; that
part of `F-36` held. Storage still is not Alpaca's tape at the open, the close
and every deploy. A live stream cannot recover what Alpaca does not send, so
only a repair from REST makes stored bars Alpaca's:
- (a) the nightly backfill replaces a differing live SIP bar with Alpaca's
  (storage converges the next night);
- or the same replacement run shortly after each minute closes (storage
  converges within minutes; a few REST calls a minute).

Either leaves the bus bar a live strategy saw as it was. Separately, a `preStop` delay
and a readiness gate on the subscription would close the deploy handover.

**Chosen 2026-10-16: (a), the nightly repair** ("go with (a), the nightly
fix"). Built as `backfill --repair-live`, passed by the gap-stats CronJob;
BACKLOG `F-36` has the design and tests. Its first host run is 2026-10-17
00:40Z, and its window reaches back to 10-13 19:57Z, so the 14th's, 15th's
and 16th's short minutes are all in it.

**The deploy handover, 2026-10-16** (operator: "do the deploy handover fix
too"). feed-handlers now reads ready only once each armed Alpaca market-data
stream has read Alpaca's answer to its subscribe, and the old pod streams
5 s past that (`preStop`). BACKLOG `F-36` has the design and the tests. It
can be seen working only on a deploy during a session, by that night's
comparison.

## Nightly repair, first run (gap-stats, 2026-10-17 00:40Z)

The first gap-stats run with `backfill --repair-live`.
- **Job:** `gap-stats-29869960`, 00:40:00–00:40:11Z, image `b4a0906` (main, which carries `8237718`).
- **The CronJob's backfill args:** `--equities --crypto --resume --repair-live --days 1095`.
- **Read with:** devbox-diagnostics runs 38989511015 (`service=gap-stats`) and 38989586023 (`prints=`).
- **Window:** every SIP equity resumed at 10-13 19:57Z, so the 14th, 15th and 16th are all covered.

### `replaced` = `differed` for every equity

| Equity | compared | matched | differed | **replaced** | short / long / price only | `stored_as_bar` | by date: 10-14 / 10-15 / 10-16 |
|---|---|---|---|---|---|---|---|
| AAPL | 2068 | 2010 | 58 | **58** | 53 / 3 / 2 | 58 | 32 / 18 / 8 |
| SPY | 2201 | 2145 | 56 | **56** | 55 / 0 / 1 | 56 | 31 / 17 / 8 |
| SOXL | 2293 | 2231 | 62 | **62** | 60 / 0 / 2 | 62 | 34 / 20 / 8 |
| SOXS | 2292 | 2231 | 61 | **61** | 53 / 1 / 7 | 61 | 34 / 19 / 8 |
| MSFT | 1862 | 1799 | 63 | **63** | 54 / 2 / 7 | 63 | 32 / 23 / 8 |

- `live_only` 0, `mixed` 0 and `stored_beyond_bar` 0 everywhere.
- Every differing live bar folded exactly the prints md_trades holds (`stored_as_bar` = `differed`). The difference is prints that never reached storage, as on the 14th and 15th.
- This run's per-date counts are not the 2026-10-16 run's (11–16 short minutes per equity on the 15th). This run counts every differing minute, long and price-only ones included, plus the 15th's extended-hours minutes, and its window ends a day later.

### The 16th's minutes

The same eight minutes for all five equities: **13:30, 16:13, 17:41, 18:08, 19:50, 19:55, 19:59 and 20:00Z.**

**Five are the stream-wide bursts already seen on the 14th and 15th:** the open, the closing minutes and the closing cross.

**Three (16:13, 17:41, 18:08) are inside the session, at no deploy.**
- Identical across five symbols, they look like whole frames lost upstream, like the 15th's 13:39 and 13:46. That is the pattern, not proven print by print.
- The 16:16Z deploy restarted its pods about three minutes after 16:13 (its runners at 16:16:17Z).

**No differing minute at any of the 16th's four in-session deploys.** The rollouts:

| Rollout (Z) | Build | Readiness gate (new pod) | `preStop` (old pod) |
|---|---|---|---|
| about 15:21 | `e94c02c` | yes | yes |
| 15:35:05 | `c821caf` (main, without the fix) | no | yes |
| about 16:16 | `9b4ebe6` | yes | no |
| about 16:54 | `9905225` | yes | yes |

- On the 15th, every deploy left a short minute.
- Each of the 16th's four handovers had at least one half of the fix: the new pod's gate or the old pod's `preStop`. So this night is consistent with the handover fix, but one night proves only that these four lost nothing.

### Spot check: SOXS 2026-10-15 19:59

| | volume | trade_count | emitted_trade_count |
|---|---|---|---|
| Stored bar now | **608626** | **2305** | *(empty)* |
| md_trades, unchanged | 467,777 | 1,823 prints | |

The bar is Alpaca's: 608,626 shares in 2,305 trades. md_trades still holds only the 1,823 prints the stream delivered, since the repair replaces bars and leaves prints alone. With `emitted_trade_count` cleared, the consolidator will never rebuild the bar from them.

### What the next run can show

- The CronJob runs on weekdays (`40 20 * * 1-5`, New York). The next run is Monday 2026-10-19 at 20:40 ET (10-20 00:40Z), not the 18th.
- **The overlap will be short.** `--resume` anchors a day before the newest backfill-written minute (`emitted_trade_count IS NULL`). Tonight's replaced bars count as such, so the next window starts no earlier than 10-15 20:00Z and its overlap with tonight is the 16th.
- **Replaced bars are no longer live bars**, so that comparison cannot count them as differing again. What it can show:
  - that the 16th has no differing minute left;
  - that SOXS 10-15 19:59 still reads 608626 / 2305;
  - Monday's own minutes, replaced the same way.

## Nightly repair, second run (gap-stats, 2026-10-20 00:40Z)

The second gap-stats run with `backfill --repair-live`, for Monday 2026-10-19's session.
- **Job:** `gap-stats-29874280`, 00:40:01–00:40:10Z, image `ae77dd5` (main).
- **The CronJob's backfill args** still include `--resume --repair-live`.
- **Read with:** devbox-diagnostics runs 39351558855 (`service=gap-stats`), 39351562143 (`prints=SOXS.US@2026-10-15T19:59`) and 39351661076 (`prints=` for eight of the 16th's minutes).
- **Window:** every SIP equity resumed at **10-15 20:00Z**, as expected: `--resume` anchored on the bars the first run replaced (newest backfill-written minute 10-16 20:00Z).

### `replaced` = `differed` for every equity, again

| Equity | compared | matched | differed | **replaced** | short / long / price only | `stored_as_bar` | by date: 10-16 / 10-19 |
|---|---|---|---|---|---|---|---|
| AAPL | 1834 | 1824 | 10 | **10** | 6 / 4 / 0 | 10 | 4 / 6 |
| SPY | 2029 | 2016 | 13 | **13** | 7 / 5 / 1 | 13 | 6 / 7 |
| SOXL | 2150 | 2141 | 9 | **9** | 7 / 1 / 1 | 9 | 2 / 7 |
| SOXS | 2147 | 2140 | 7 | **7** | 6 / 1 / 0 | 7 | 1 / 6 |
| MSFT | 1610 | 1598 | 12 | **12** | 7 / 5 / 0 | 12 | 5 / 7 |

- `live_only` 0, `mixed` 0 and `stored_beyond_bar` 0 everywhere. Every differing live bar still folded exactly the prints md_trades holds.
- **None of the first run's eight replaced minutes on the 16th is listed again.** That holds by construction, since a replaced bar is no longer a live bar.
- **SOXS 10-15 19:59 still reads 608626 | 2305**, with `emitted_trade_count` empty, so nothing overwrote a repaired bar.

### The 16th: 18 new differing minutes, because Alpaca's bars changed

The expectation was no differing minute on the 16th. Instead there are 18, none of them a minute the first run listed:

| Equity | 10-16 minutes (Z) |
|---|---|
| AAPL | 12:26, 14:25, 19:42, 20:07 |
| SPY | 13:36, 19:42, 19:46, 20:02, 20:06, 20:53 |
| SOXL | 09:26, 19:42 |
| SOXS | 19:42 |
| MSFT | 18:25, 19:42, 19:46, 20:02, 20:07 |

The first run, on 10-17 at 00:40Z, compared all of these minutes and found them matching. **Our side of each did not move:**
- md_trades holds the same prints, every one received about 40 ms after its event time;
- none carries a correction (`replaces_seq` is empty on all of them);
- the live bar still folded exactly those prints.

**So Alpaca's REST bar for the minute changed after the first run.** Eight of the minutes, print by print against Alpaca's bar as it now stands (run 39351661076):

| Minute | Ours / Alpaca's now (volume, trades) | The difference |
|---|---|---|
| MSFT 18:25 | 522,861 / 22,861; 777 / 776 | one 500,000-share print, conditions `@,7,V` (qualified contingent) |
| MSFT 20:07 | 26,031 / 267; 35 / 34 | one 25,764-share print, `@,T,W` (average price) |
| AAPL 20:07 | 52,150 / 1,510; 29 / 27 | two prints, 47,746 + 2,894 shares, `@,T,W` |
| SPY 20:02 | 143,955 / 125,732; 503 / 502 | one 18,223-share print, `,T,P` (prior reference price) |
| SPY 13:36 | 123,901 / 120,021; 1,900 / 1,899 | one 3,880-share print, `,4,B` (derivatively priced) |
| AAPL 12:26 | 128,470 / 128,455; 2,072 / 2,071 | one 15-share print; the minute holds 33 of that size, so it cannot be named |
| SOXS 19:42 | 96,367 / 96,365; 581 / 579 | two 1-share prints; four `,4,I` prints of that size, so they cannot be named |
| SOXL 09:26 | 8,898 / 8,898; 143 / 143 | open 105.45 / 105.44, volume and trades equal |

- **Where the print can be named,** Alpaca's bar now leaves out a trade reported with an average-price, qualified-contingent, prior-reference or derivatively-priced condition. On 10-17 its bar still held it.
- **Why is not established.** Alpaca may have recomputed the session's bars excluding those conditions, or the trades may have been cancelled upstream after the session without a correction reaching our stream.
- **This run replaced all 18,** so the stored 16th now holds Alpaca's bars as they stand tonight.

### Monday 10-19: the same pattern as the 14th–16th

- **Every equity's 10-19 minutes are 13:30, 15:56, 17:43, 19:50, 19:59 and 20:00Z.** SPY, SOXL and MSFT also have 19:55. That is the open, the closing minutes and the closing cross, plus two in-session minutes (15:56, 17:43) common to all five, like the 16th's 16:13, 17:41 and 18:08.
- **None falls at a deploy's minute.** 10-19 had five in-session rollouts:
  - 14:20:28–14:20:37Z (`7021604`);
  - 15:51:12–15:51:28Z (`655d1a9`);
  - 15:54:34–15:54:48Z (`1036c90`);
  - 16:15:57–16:16:13Z (`d3f1920`);
  - 19:52:40–19:52:56Z (`cab28f7`).
- **15:56 begins 72 s after the 15:54 rollout ended, and 4.5 minutes after the 15:51 one.** These were two handovers 3 minutes apart. Whether 15:56 is a handover loss is not established: the pods' start and stop times were not read. Its size, SOXL short 110 of 2,243 trades, is like 17:43's, 133 of 2,959, which falls at no deploy.

### What this changes

- **The PLAN box "the next run counts no differing minute in its overlap with the first" did not hold, and cannot as worded.** Alpaca revises its bars after the first night's read, so a later read of the same day can differ again with nothing lost on our side.
- **What did hold:**
  - `replaced` = `differed` on both nights;
  - a replaced bar is never overwritten (SOXS);
  - the stored bars follow Alpaca's as they stand at each night's read.
- **Each session gets two reads.** `--resume` anchors a day before the newest backfill-written minute, so tonight's run covers the 16th and the 19th, and tomorrow's will cover the 19th again. A revision Alpaca makes after a day's second read is not followed.
