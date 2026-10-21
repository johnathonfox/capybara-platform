# F-40 on the paper host, 2026-10-21: a restarted runner decides the bucket it was owed

**Code:** #284 (`e0215b5`, merged 2026-10-20). Warm-up hands the newest
stored bucket to the live roller even when it has ended, and the next minute
decides it (`warmup::SeedBuilder::finish`, `driver::Buckets`).
**Host:** `capybara-paper`. Every read here is read-only (devbox-diagnostics),
and nothing was sent.

## The restart, between the two sessions

- **Commit:** `2095b0c`, pushed 2026-10-21 00:34Z to `devbox/f40-overnight`.
  It is main (`77e9df7`) merged into the work branch, with a tree identical
  to main's. A new commit was needed because the host already ran main's
  images, so pushing main again would have restarted nothing.
- **Deploy:** ci run 39522090833, all checks green. deploy-devbox rolled out
  every deployment from 00:43:53Z to 00:44:09Z.
- **Both runners** booted on `2095b0c` at 00:44:03Z, with restart count 0
  through the reads below.
- **An earlier restart:** main's deploy of the #285 docs (ci run 39506912159,
  finished 22:27Z on 10-20) had restarted them too. Neither bucket could be
  decided in that window: SOXL's Tuesday bucket was still open until 00:00Z
  (an extended-session daily bar), and AAPL's next minute was 13:30Z.

## What each runner logged at boot

```
{"timestamp":"2026-10-21T00:44:04.404536Z","level":"INFO","fields":{"message":"warm-up: the newest stored bucket has ended but was never decided; it will be decided when the next minute arrives (F-40)","symbol":"SOXL.US","minutes":960},"target":"bot_runtime::driver"}
{"timestamp":"2026-10-21T00:44:03.666953Z","level":"INFO","fields":{"message":"warm-up: the newest stored bucket has ended but was never decided; it will be decided when the next minute arrives (F-40)","symbol":"AAPL.US","minutes":15},"target":"bot_runtime::driver"}
```

- **SOXL (`soxl-us-c48c` v2, 1d, extended):** Tuesday's whole extended day,
  960 minutes from 04:00 to 20:00 ET.
- **AAPL (`aapl-us-f1fd` v1, 15m):** Tuesday's last 15m bucket, 19:45Z
  (15 minutes).

Both were read by devbox-diagnostics runs 39523502707 and 39523505846
(00:48Z), with no decision yet.

## The owed decisions, at the next minute

**SOXL**, when Wednesday's extended session opened (run 39567140115, 08:09Z):

```
{"timestamp":"2026-10-21T08:01:00.744487Z","level":"INFO","fields":{"message":"bar closed: decision","symbol":"SOXL.US","bar_open":"2026-10-20T08:00:00.000000Z","close":"104.8","position":"flat","signals":"rsi2_washout: RSI(2) 65.54 (enter below 10, exit above 60) -> exit","decision":"no order"},"target":"bot_runtime::driver"}
```

**AAPL**, at the regular open (run 39609517468, 13:36Z):

```
{"timestamp":"2026-10-21T13:31:00.876352Z","level":"INFO","fields":{"message":"bar closed: decision","symbol":"AAPL.US","bar_open":"2026-10-20T19:45:00.000000Z","close":"339.73","position":"34","signals":"rsi_soft_dip: RSI(14) 41.39 (enter below 50) -> entry","decision":"no order"},"target":"bot_runtime::driver"}
```

- **No orders.** SOXL's signal was an exit while flat, and AAPL's an entry
  while already holding 34. Neither sent an order.
- **No bucket decided twice.** Each runner's log since its 00:44Z boot holds
  exactly one decision, for the owed bucket. The runner before it (22:27Z to
  00:44Z) could not have decided either bucket: the minute that closes each
  one arrived only after it was replaced.

## Before the fix

On 2026-10-19, `soxl-us-c48c` v2 restarted Sunday 22:24Z (the #252 deploy)
and logged no decision for Friday 10-16's bar at Monday's first pre-market
minute. devbox-diagnostics run 39259220037 showed the boot, a warm-up of 600
daily bars, then no `bar closed` line, with the heartbeat current. That is
the day F-40 was opened for.

## Mid-session, too

On 2026-10-20 the #284 deploy restarted `aapl-us-f1fd` at 16:05:56Z, inside
its open 16:00Z bucket. It decided that bucket once, at 16:16:00Z
(`docs/verification/2026-10-20-f43-split-ledger.md`).

Account untouched: these reads sent nothing, and neither decision placed an
order.
