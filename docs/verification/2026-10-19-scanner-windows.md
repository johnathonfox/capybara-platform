# Scanner after hours on the paper host, Monday 2026-10-19: #227, one defect (F-42), and #228's after-hours freshness

**Date:** 2026-10-19 (Monday), 16:49 ET to 16:56 ET (20:49Z to 20:56Z).
**Host:** `capybara-paper` (devbox overlay). Every read here is read-only:
core-api's board routes, the scanner's log, and Alpaca's and Massive's
market-data endpoints. No order.
**Build:** every service on `cab28f7` (the scanner pod started 19:52:46Z).
**Reads:**
- paper-run `ah-check` and `massive-snapshot` (run 39322489780, 20:49Z);
- devbox-diagnostics run 39322488400 (`service=scanner`, 200 log lines,
  19:52Z to 20:49Z);
- paper-run `ah-vol` (run 39323389729, 20:55Z), the probe below.

## #227: the after-hours board publishes, and its change holds by hand

At 20:49:19Z `GET /scanner/afterhours` held the board generated at 20:48:36Z:
`window: afterhours`, `feed: sip`, `full_tape: true`, 12,358 scanned, 300
ranked, 153 unrankable, 851 dropped as non-equity, `facts_as_of`
`2026-10-16`. Its 300 rows are in order of |`chg_vs_close_pct`|.

Its top three, recomputed as (last − close) ÷ close × 100 to four places, with
the close checked against Alpaca's own SIP trades stamped 20:00:00Z:

| Symbol | `last` | `session_close` | published | recomputed | Alpaca closing print (cond. `6`) | Alpaca latest trade |
|---|---|---|---|---|---|---|
| SXTC | 0.061 | 0.1112 | −45.1439 | −45.1439 | 0.1112, 20:00:00.005Z | 0.06, 20:49:17Z |
| NWGL | 0.1558 | 0.119 | 30.9244 | 30.9244 | 0.119, 20:00:00.038Z | 0.1501, 20:49:17Z |
| NCPL | 1.97 | 1.63 | 20.8589 | 20.8589 | 1.63, 20:00:00.103Z | 1.96, 20:49:19Z |

Each close is the official closing cross (condition `6`, Nasdaq). Each latest
trade is after the board's 20:48:36Z pass, so it differs from the board's
`last` by one more print.

**The regular board** answered `{"scan":null}` at 20:49Z. That is by design:
its last pass published at 19:59:54Z, and a board's 300 s TTL lets a window
that has stopped read as absent (`services/scanner/src/publish.rs`, "Why a
TTL").

**Passes:** every pass from 20:01:09Z to 20:49:42Z published with
`failed_batches` 0 and `split_adjusted` 5 (the day's 7 splits, read again at
the window's first pass). `no_window_trade` was 73 to 76.

PLAN's "#227 paper host" box is ticked by this record: a regular pass
(13:46Z, the pre-market record) and an after-hours pass published, and an
after-hours row's change was hand-checked against the vendor's prints.

## F-42: the after-hours board had no volume column until 16:30 ET

Every after-hours pass from 20:00:56Z to 20:29:14Z (26 passes) logged:

```
WARN window volumes unavailable; publishing the board without a volume column
error: window volumes 400 Bad Request: {"message":"end should not be before start"}
```

From 20:30:39Z the warning stops and rows carry `window_vol` (SXTC 32,462,195
at 20:48Z).

**Cause.** After hours the scanner sums two bars requests
(`vendor::volume_spans`): minute bars from 16:01 to 16:29 ET, so the 16:00
closing cross is not counted, then half-hour bars from 16:30 with no `end`.
Before 16:30 the second request's `start` is in the future, and Alpaca's
default `end` is now. One failed request fails the whole volume read, so the
board published with no volumes for its first half hour every session.

**Probe** (`ah-vol`, 20:55:53Z, Alpaca SIP bars for AAPL, TSLA and SOXL):

| Request | Answer |
|---|---|
| A: 30Min, `start` now + 10 min, no `end` | **400** `end should not be before start` |
| B: 1Min, `start` now − 10 min, `end` now + 20 min | 200, bars |
| C: 1Min, `start` now + 5 min, `end` now + 20 min | 200, no bars |
| D: 30Min, `start` now − 10 min, no `end` | 200 |

A reproduces the log's error. B shows that a future `end` is accepted, so the
minute span is safe before 16:29. C shows that a span starting in the
future, but with a later `end`, is answered with no bars rather than refused.

**Fix** (this change): `volume_spans` takes the current minute and leaves out
a span that has not started. The unit test
`a_span_that_has_not_started_is_not_asked_for` covers 16:00 (no span), 16:01
and 16:29 (the minute span only) and 16:30 (both). It fails if the filter is
removed. **Still to see on the host:** after the deploy, the after-hours
passes between 20:01Z and 20:29Z publish with volumes and no warning (PLAN).

## Not checked

- **`unrankable` fell from 797 to 153** over the window's first quarter hour
  (797 at 20:01Z, 285 from 20:11Z, 153 from 20:16Z), while `no_window_trade`
  stayed near 75. The drop is in the other unrankable reason after hours: no
  close today. A plausible reading is that Alpaca's daily bar takes the
  official close over several minutes after 16:00, but this was not read.
  Meanwhile about 640 symbols are missing from the after-hours board for its
  first 15 minutes.
- **Two of the top ten carried no volume** at 20:48Z (GLE, YSXT) while the
  rest did. That is consistent with their only after-hours prints falling in
  the closing minute, which the minute span leaves out by design. Their bars
  were not read.

## #228: Massive's snapshot after hours

`GET /v2/snapshot/locale/us/markets/stocks/tickers` at 20:49:23Z:
- 13,285 tickers, 5.58 MB, in 0.81 s;
- every ticker has `day`, `min` and `prevDay`, and none has `lastTrade` or
  `lastQuote` (this plan);
- the newest `min` bar of any ticker is 20:33:00Z, 16.4 minutes old: 0 tickers
  under 5 minutes, 625 at 5 to 20, 8,580 at 20 to 60, 4,080 older;
- AAPL's `updated` was 20:34:00Z, while Alpaca's latest AAPL trade was
  20:47:15Z.

This matches the pre-market measurement (16.3 minutes at 09:21 ET): on this
plan the snapshot is 15-minute delayed in every window, so it cannot feed a
live board.
