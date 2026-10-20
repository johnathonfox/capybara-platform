# F-43 on the paper host, 2026-10-20: AMTD's split reaches the ledger

**Date:** 2026-10-20 (Tuesday), 16:05Z to 16:15Z, regular session.
**Host:** `capybara-paper` (devbox overlay). Every read is read-only:
devbox-diagnostics on core-api and the two bot runners. No order.
**Build:** every service on `e0215b5` (main after #284), deployed 16:05Z to
16:06Z by ci run 39453266916 (rust, integration, contracts and images green;
deploy-devbox rolled out, disarm check and bot egress check passed).
**Reads:**
- devbox-diagnostics run 39455845135, `service=core-api tail=400`, 16:15Z;
- before the deploy: devbox-diagnostics run 39430760104, core-api, 13:29Z
  (log lines 13:15:03Z to 13:28:47Z, on `bce6f4c`).

## Before: the ledger said 10, the broker 0.166666667

AMTD's 1:60 reverse split (ex-date 2026-10-19) left the paper account holding
0.166666667 shares at a $0 cost basis, while core-api's ledger still held the
10 bought that morning. Every reconcile pass from 13:15:06Z to 13:28:47Z (14
of 14) logged, identically:

```
{"level":"WARN","fields":{"message":"ledger disagrees with broker truth after fee correction","instrument_id":"AMTD.US","ledger":"10","broker":"0.166666667"},"target":"core_api::reconcile::sweep"}
{"level":"WARN","fields":{"message":"ledger/broker divergence check","div":"DivergenceStats { compared: 2, diverged: 1, errors: 0 }"},"target":"core_api::reconcile::sweep"}
```

## After: both legs recorded on the first pass, no divergence since

core-api's pod `core-api-59c788bc8d-xf6st` booted on `e0215b5` at 16:05:52Z
("routes mounted; service is ready"). Its first reconcile pass, verbatim:

```
{"timestamp":"2026-10-20T16:05:56.383636Z","level":"INFO","fields":{"message":"recorded split leg","instrument_id":"AMTD.US","qty_delta":"-10","activity_id":"20261019000000000::c815d17b-30be-4aff-927a-e6d96d02005d"},"target":"core_api::reconcile::sweep"}
{"timestamp":"2026-10-20T16:05:56.384730Z","level":"INFO","fields":{"message":"recorded split leg","instrument_id":"AMTD.US","qty_delta":"0.166666667","activity_id":"20261019000000000::49728217-2fb4-44d7-9461-bb970452d3cd"},"target":"core_api::reconcile::sweep"}
{"timestamp":"2026-10-20T16:05:56.684337Z","level":"INFO","fields":{"message":"adjustment ingest complete","adj":"AdjustmentStats { seen: 1, inserted: 0, skipped: 1, errors: 0, costs_recorded: 0 }"},"target":"core_api::reconcile::sweep"}
{"timestamp":"2026-10-20T16:05:56.684354Z","level":"INFO","fields":{"message":"split ingest wrote rows","splits":"SplitStats { seen: 2, inserted: 2, skipped: 0, errors: 0 }"},"target":"core_api::reconcile::sweep"}
```

- The two activity ids are the two legs of the captured page
  (`services/core-api/tests/fixtures/alpaca_activities_split_amtd.json`,
  REMOVE and ADD, `group_id` `db16221b-…`), and the symbol resolved to
  `AMTD.US`.
- The divergence check runs right after the split ingest in the same pass.
  It logs only when something diverges or errors (`sweep.rs`, `tick`). From
  this first pass (16:05:56Z) to the last in the read (16:15:30Z), ten
  passes, neither "ledger disagrees with broker truth" nor "ledger/broker
  divergence check" appears. So the ledger's AMTD.US is the broker's
  0.166666667 on every pass, with `diverged: 0, errors: 0`.
- Later passes write nothing: "split ingest wrote rows" is logged only when a
  row is inserted or fails, and none appears after 16:05:56Z. The walk
  re-reads both legs every pass (from inception), and the primary key
  `broker_activity_id` skips them. That is the idempotent re-read
  `reconcile_tick_it` checks.
- core-api: 1/1 Running, restart count 0. The only WARNs in the read are two
  "slow statement" lines on the bars query (pre-existing, not reconcile).

## Not shown on the host

FIFO's split handling (lots rescaled by added/removed, cost and owner kept)
is covered by the unit and Postgres tests in #284, not by this read. AMTD's
lot is still open, so no realized P&L figure depends on it yet.

## Bot runners on the same deploy (F-40, mid-session)

Both runners rolled to `e0215b5` at 16:05:56Z with restart count 0
(devbox-diagnostics runs 39455849647 and 39455853586):

```
aapl-us-f1fd  warm-up: engine seeded from history  raw_bars 13649   timeframe_bars 600  open_bucket_minutes 5
soxl-us-c48c  warm-up: engine seeded from history  raw_bars 719705  timeframe_bars 600  open_bucket_minutes 485
```

Each booted into an open bucket (AAPL's 16:00Z 15m bucket, SOXL's daily),
so neither logged the F-40 owed line, as expected. AAPL decided the bucket it
booted into once, when the 16:15Z minute closed it (devbox-diagnostics run
39456425476, 16:19Z):

```
{"timestamp":"2026-10-20T16:16:00.970378Z","level":"INFO","fields":{"message":"bar closed: decision","symbol":"AAPL.US","bar_open":"2026-10-20T16:00:00.000000Z","close":"340.5434","position":"34","signals":"rsi_soft_dip: RSI(14) 41.46 (enter below 50) -> entry","decision":"no order"},"target":"bot_runtime::driver"}
```

F-40's own check is a restart between 00:00Z and 08:00Z; it has its own
record.

Account untouched: this check placed no order.
