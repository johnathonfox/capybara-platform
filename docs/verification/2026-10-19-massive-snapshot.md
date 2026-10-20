# Massive's all-tickers snapshot against Alpaca's, Monday 2026-10-19 (#228)

**Date:** 2026-10-19 (Monday): pre-market 09:21 ET, after hours 16:49 ET,
18:44 ET and 18:46 ET (13:21Z, 20:49Z, 22:44Z, 22:46Z).
**Host:** `capybara-paper`. Every read here is read-only: GETs to Massive and
to Alpaca's market data, with no order and no core-api call.
**Plan:** Massive Stocks Starter, as the key reads: 15-minute delayed, with
snapshots but no trades or quotes. Pricing as listed on massive.com/pricing on
2026-10-19:

| Plan | Price | Data | Trades | Quotes |
|---|---|---|---|---|
| Starter | $29/month | 15-minute delayed | no | no |
| Developer | $79/month | 15-minute delayed | yes | no |
| Advanced | $199/month | real time | yes | yes |

**Reads:** paper-run `massive-snapshot` (runs 39259289846 and 39322489780),
`massive-close` (run 39336979388) and `massive-split` (run 39337306717). The
three five-symbol bodies are fixtures in `crates/context-sources/tests/fixtures/massive`,
each matched against the sha256 the host printed.

## Freshness: 15 minutes delayed in every window

| | 09:21 ET | 16:49 ET |
|---|---|---|
| Tickers in one call | 13,252 in 1.32 s (3.9 MB) | 13,285 in 0.81 s (5.6 MB) |
| Newest `min` bar of any ticker | 16.3 min old | 16.4 min old |
| Tickers with `lastTrade` / `lastQuote` | 0 / 0 | 0 / 0 |

Alpaca's SIP latest trades for the same symbols were seconds old. A board
built from this snapshot would be a quarter of an hour behind, so the scanner
must not read it on this plan (`SCANNER_MASSIVE_SNAPSHOT` stays off).

## What its blocks hold

**`day` is today's session and `prevDay` the previous one, in every window.**
- At 09:21 ET `day` was all zeros on every ticker, and `prevDay` was Friday's
  bar (SOXL 93.67).
- After hours, both matched Alpaca's SIP snapshot taken in the same second
  (22:44Z) on all five symbols:

| Symbol | Massive `day.c` | Alpaca `dailyBar.c` | Massive `prevDay.c` | Alpaca `prevDailyBar.c` |
|---|---|---|---|---|
| AAPL | 342.94 | 342.94 | 343.46 | 343.46 |
| TSLA | 368.06 | 368.06 | 354.72 | 354.72 |
| SOXL | 98.65 | 98.65 | 93.67 | 93.67 |
| NVDA | 217.09 | 217.09 | 214.13 | 214.13 |
| SPY | 766.48 | 766.48 | 763.25 | 763.25 |

So after hours `day.c` is the close, not the latest after-hours trade: AAPL's
newest Massive minute bar closed at 343.09 while `day.c` stayed 342.94. For
AAPL, TSLA and NVDA it is the condition-`6` closing print Alpaca stamps
20:00:00Z. SOXL's condition-`6` print was 98.76; both vendors carry 98.65.

**`prevDay` is split-adjusted; Alpaca's bars are not.** On the ex-date of
five reverse splits (from Alpaca's corporate actions, the F-41 record):

| Symbol | Split | Alpaca `prevDailyBar.c` | × ratio | Massive `prevDay.c` |
|---|---|---|---|---|
| AMTD | 1:60 | 0.4979 | 29.874 | 29.874 |
| CAPS | 1:30 | 0.087 | 2.61 | 2.61 |
| OBAI | 1:20 | 0.1401 | 2.802 | 2.802 |
| FRGT | 1:10 | 0.1484 | 1.484 | 1.484 |
| GP | 1:5 | 0.322 | 1.61 | 1.61 |

The volume is adjusted too: AMTD's `prevDay.v` is 5,683.3 where Alpaca's
341,003 ÷ 60 is 5,683.4. The scanner's F-41 adjustment must therefore never
be applied to a Massive row. It only tags it.

**Volumes:**
- `day.v` and `min.av` are the whole day's accumulated volume (AAPL
  34,591,752 in both), never one window's. A window's volume still needs bars.
- Massive's volumes run a fraction of a percent under Alpaca's. AAPL's
  previous session is 59,946,369 on Massive against Alpaca's 60,151,527
  (−0.34%).
- Some volumes arrive as exponent-form fractions (`5.9946368513045e+07`).

## Still unknown until the upgrade

- What `lastTrade` and `lastQuote` look like on the wire, and how fresh they
  are.
- Whether `min.av` before the open equals Alpaca's pre-market volume. On
  Starter at 09:21 ET it held AAPL 423,932, but the comparison was not made.
  If it does, it would give a pre-market volume on every row, which is what
  #228 is for.

Both are the first steps of arming, in PLAN under #228.
