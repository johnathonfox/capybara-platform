# Scanner on the paper host, Monday 2026-10-19: #225, #227, #231, #228, and two defects

**Date:** 2026-10-19 (Monday), 08:44 ET to 09:48 ET (12:44Z to 13:48Z).
**Host:** `capybara-paper` (devbox overlay). Every read here is read-only:
core-api's board route, the scanner's log, Alpaca's and Massive's market-data
and corporate-actions endpoints. The only orders are the operator's own
(#230, recorded separately).
**Build:** every service on `88786b7` (#252). The scanner fix in #270
(`d4fd60f`) was not deployed yet.
**Reads:**
- the operator's screenshot of the pre-market board, 12:44:51Z;
- devbox-diagnostics run 39259215279 (`service=scanner`, 200 log lines,
  09:49Z to 13:19Z) and run 39259220037 (`service=bot-runtime-soxl-us-c48c`,
  `bots=yes`);
- paper-run `massive-snapshot` (run 39259289846, 13:21Z),
  `scanner-board` (run 39263076689, 13:46Z) and `ca-splits`
  (run 39263193622, 13:47Z).

## #225: warrants, units and rights are left out

- **Excluded:** the published board says `dropped_non_equity: 851` (the
  operator's screenshot and the 13:46Z regular board). The ~850 the PLAN box
  expected.
- **Scanned:** `scanned` is 12,354 on every pre-market pass (200 of 200
  passes, 09:49Z to 13:19Z) and 12,358 on the regular board, against about
  13.1k before #225.
- **Top 50:** `scanner-board` read the regular board's top 50 and flagged
  none as a five-letter `W`/`U`/`R` or a dotted warrant, unit or right class.
  The pre-market board had expired by then (TTL), so its top 50 was not read;
  the screenshot's 13 rows hold none either (EOSU is a four-letter share, not
  a unit). The rule is the same universe for every window.
- The day's universe-refresh log line was older than the 200-line tail and
  was not read.

## #227: the pre-market and regular boards publish

- **Pre-market:** 200 "published scan" lines with `window=premarket`, one
  about every 63 s, `failed_batches` 0 on every one, `unrankable` 57. The
  board's volume column is "Pre-market vol" (`window_vol`).
- **Regular:** at 13:46Z `GET /scanner/regular` held `window: regular`,
  `feed: sip`, `full_tape: true`, 300 ranked, 59 unrankable.
- **After hours:** not yet; that is the 20:40Z check-in (#227's box stays
  open).
- **Restarts:** the scanner pod restarted 8 times during Sunday's #252 deploy
  (22:24Z): `failed to lookup address information: Temporary failure in name
  resolution` at start, exit 1. It has run since without a restart.

## #231 stage 1: `vol_x_adv20`

- 281 to 288 of the 300 pre-market rows carried `adv20` on each pass
  (`with_adv20`), and `facts_as_of` is `2026-10-16`, the universe facts' own
  `as_of` (#226 record).
- Hand-checked on the regular board, published `window_vol` ÷ published
  `adv20` (the `facts:universe` field) to four places:

  | Symbol | `window_vol` | `adv20` | computed | published |
  |---|---|---|---|---|
  | SLN | 8,223,878 | 1,091,968.16807235 | 7.5312 | 7.5312 |
  | FUFU | 4,106,464 | 114,089.08760685 | 35.9935 | 35.9935 |
  | AAME | 6,094,656 | 42,273.86848 | 144.1708 | 144.1708 |
  | IRON | 1,051,430 | 630,750.24791765 | 1.6670 | 1.667 |

- A row with no window volume (ZONE) or no facts (the five splits below)
  shows no ratio, as designed.

## #228: Massive's snapshot is 15 minutes delayed on this plan

`massive-snapshot` at 13:21:16Z (09:21 ET):
- 13,252 tickers in 1.32 s (3.9 MB); every one carries `day`, `min` and
  `prevDay`, none `lastTrade` or `lastQuote`.
- **The newest `min.t` is 13:05:00Z, 16.3 minutes old, on every ticker:**
  0 under 5 minutes, 1,000 at 5 to 20, 1,728 at 20 to 60, 10,524 older.
  `updated` for the five probe symbols is 13:06:15Z or earlier. Alpaca's SIP
  latest trades for the same five were 1 to 7 seconds old.
- `day` is all zeros pre-market (it has not rolled); `todaysChangePerc`
  moves (SOXL +11.17% against Friday's 93.67).
- So on this plan Massive cannot feed a live board. #228 stays open; its
  decision now has this measurement.

## Defect 1: reverse splits top the regular board (`F-41`)

The regular board's top five at 13:46Z were AMTD, CAPS, OBAI, FRGT and GP,
each ranked on a gap of hundreds or thousands of percent. Alpaca's corporate
actions (`ca-splits`) list each as a reverse split with ex-date 2026-10-19,
and the snapshot's `prevDailyBar.c` is the unadjusted pre-split close:

| Symbol | ratio | prev close | last | board gap | split-adjusted |
|---|---|---|---|---|---|
| AMTD | 1:60 | 0.4979 | 26.21 | +5,164% | −12.3% |
| CAPS | 1:30 | 0.087 | 2.79 | +3,107% | +6.9% |
| OBAI | 1:20 | 0.1401 | 2.82 | +1,913% | +0.6% |
| FRGT | 1:10 | 0.1484 | 1.4498 | +877% | −2.3% |
| GP | 1:5 | 0.322 | 1.58 | +391% | −1.9% |

None has `adv20` (new CUSIPs). The operator's #230 attempts this morning were
on three of them (GP, CAPS, AMTD).

## Defect 2: SOXL v2 made no decision for Friday's bar (`F-40`)

`soxl-us-c48c` v2 (`1d`, `sessions: extended`) should have decided Friday
10-16's bar at Monday's first pre-market bar. It logged no `bar closed` line:
- it booted at 2026-10-18 22:24:44Z (the #252 deploy; one prior exit was
  core-api unreachable at start);
- warm-up seeded 600 daily bars at 22:24:46Z, `open_bucket_minutes: 0`;
- nothing after. Heartbeat current (`13:20:50`, version 2), no order, no
  refusal.

Warm-up treats a bucket that has ended as complete and replays it with every
intent discarded (`bot-runtime/src/warmup.rs`, `finish`); live, a bucket is
decided only when the next bucket's first bar arrives. A restart between
Friday 20:00 ET and Monday 04:00 ET therefore swallowed the decision. The
next live decision is Tuesday's first pre-market bar, for today's bar,
provided the runner is not restarted between 20:00 ET tonight and 04:00 ET
tomorrow.

## Not verified here

- #227's after-hours board and its `chg_vs_close_pct` hand-check (20:40Z).
- #225's pre-market top 50 (expired before it was read; the regular top 50
  stands in).
- #270's fix on the host (not deployed: CI's `rust` job waits on the `shared`
  runner).
