# The reconnect backfill covers the whole gap, once (#110)

**Date:** 2026-09-16 · **Issue:** #110

## Defect

`BACKFILL_ENABLED` (off in every overlay) fetched `(last_ts, now]` when a
session **ended**, before the backoff sleep and the reconnect handshake.
- Trades printed during the sleep and the handshake were never fetched.
- Backfilled trades did not advance `last_ts`, so each failed reconnect
  re-emitted a growing window.
- Alpaca's `start` is inclusive, so the boundary trade was produced twice.

`md_trades` dedupes on its key, but the bar aggregator folds every trade it is
given, so the duplicates inflated volume.

## Decision: fix it, not remove it

REST gap backfill on reconnect is part of the recorded market-data design
(`docs/architecture/OVERVIEW.md`, PLAN.md phase 1), so deleting it would undo a
settled decision. The defects are local to the window arithmetic, so this change
fixes them.

## Fix

- The window is fetched **after** the new session has authenticated and
  re-subscribed, and before its first live frame is read. That puts the missed
  prints on the bus ahead of the live ones, and the sleep and handshake are now
  covered.
- The window end reaches 2 s past "subscribed", to cover the vendor applying the
  subscription late.
- `GapTracker` replaces the `last_ts` map. Per instrument, it holds the newest
  print's timestamp and the ids at that timestamp.
  - A backfilled print already seen at the window start is skipped, which fixes
    the inclusive `start`.
  - Backfilled prints advance the edge.
  - A print fetched and then delivered live is produced once; the live copy is
    dropped, and the new `feed_backfill_overlap_dropped_total` counter counts it.
  - Id 0 ("no usable id") is never treated as a duplicate.
- A failed reconnect fetches nothing, so no window is re-emitted.

Still not repaired: bars for minutes the consolidator already emitted while the
feed was away. It refuses a late trade for an emitted minute (#88), so a long
outage fills `md_trades` but not those bars. REST data that lags real time can
also still miss a print in the last moments before a reconnect.

## Evidence

Real `feed-handlers` binary with `BACKFILL_ENABLED=true`, against a local fake
Alpaca that serves ONE tape (an AAPL trade every 100 ms, ids 1, 2, 3, …) both
live over a websocket and over REST with inclusive `start`/`end`. The server
drops the first socket after 4 s and delays the reconnect's `authenticated`
reply by 1.5 s. Dummy credentials; no vendor connection. The AAPL trade ids on
`md.trades.v1` (throwaway Redpanda) were compared with the tape.

origin/main (`62e0b84`):

```
produced 115 trades covering tape ids 11..149
  missing ids (25): [51 … 75]        (the sleep + handshake)
  duplicated ids (1): [50]           (inclusive start)
REST AAPL start=…11.604407Z end=…11.665100805Z -> ids [50]..[50]
```

This branch:

```
produced 140 trades covering tape ids 11..150
  missing ids (0): []
  duplicated ids (0): []
REST AAPL start=…19.099425Z end=…23.663091172Z -> ids [50]..[75]   (25 produced; 50 skipped)
```

`GapTracker` unit tests:
- no window before anything is seen;
- the edge ignores out-of-order prints;
- the inclusive start does not duplicate the edge print;
- a backfilled print delivered live is dropped once;
- backfilled prints advance the next window;
- id-less prints are never deduplicated.

## Review follow-up: prints are keyed by (exchange, id)

Alpaca documents a trade id as "Trade ID sent by the exchange" (market-data
OpenAPI, `i`), with no wider uniqueness (see
`2026-09-16-trade-corrections-reach-storage.md`). `GapTracker` therefore keys a
print by `(exchange, id)`: at the window-start instant, and when dropping the
live copy of a backfilled print. The same id on another exchange is a different
print and reaches the bus
(`the_same_id_on_another_exchange_is_a_different_print`).

The exchange comes from `Trade.exchange`, added in #149, so this PR is stacked
on #149, which is stacked on #153 (their `session()` edits conflicted and are
resolved here). Re-run of the fake-tape E2E on the stacked branch: 140 trades,
ids 11..150, 0 missing, 0 duplicated.
