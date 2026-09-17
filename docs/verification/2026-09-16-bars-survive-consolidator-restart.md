# 1m bars survive a consolidator restart (#88) — verified 2026-09-16

## Defect
The bar aggregator's consumer group auto-committed offsets of trades already
folded into the in-memory open bar. A restart mid-minute rebuilt that minute
from the later trades only and published it as whole. Separately, the 10s
wall-clock flush removed a bar, so a late trade for the same minute opened a
second bar with the same `ts_open_ns`.

## Fix
- `Aggregator` remembers the newest emitted bucket per instrument and refuses
  trades for an emitted minute (`AggError::AlreadyEmitted`).
- Manual commits (`checkpoint.rs`): per partition, the committed offset is the
  first trade of the earliest open bar (or everything read), and the offset
  metadata carries the emitted watermarks for that partition's instruments.
  A restart re-reads open bars from their first trade and is seeded with the
  watermarks, so re-read trades of already-emitted minutes are refused.
- The wall-clock flush closes a bar only when its partition is read up to the
  broker's high watermark, so a replaying or lagging partition cannot close a
  minute before its remaining trades are read.
- A failed bar produce retries instead of dropping the bar; blocking broker
  calls run under `block_in_place`; the consolidator deploys with `Recreate`
  so one process owns the group.

## Evidence
Throwaway Redpanda v24.2.7 (3 partitions per topic), `synth` producing a trade
for each of 7 instruments every 250ms (240 per instrument-minute),
`consolidator` SIGKILLed at :20 of a minute and restarted at :25. Every bar on
`md.bars.1m.v1` compared with the trades on `md.trades.v1` for its minute.

| binary | crash minute, per instrument | wrong instrument-minutes (3 minutes) |
|---|---|---|
| `main` @ 36eff1e | `trades=240 bars=[167]` / `[168]` — all 7 short | 7 |
| this change | `trades=240 bars=[240]` — all 7, one bar each | 0 |

The restarted process logged `bar checkpoint recovered partitions=2
watermarks=7`: Redpanda stores and returns the offset-commit metadata.

Not reproduced live on k3d: real trade volume at the time (after-hours IEX, a
single BTC trade in five minutes) could not separate a short bar from a quiet
one. The late-trade-after-flush path is covered by
`late_trade_after_a_flush_does_not_reopen_the_minute`.

## Deploy note
The first start after this ships resumes from the old group's auto-committed
offset with no watermarks, so that one restart behaves like before.
