# 2026-12-07 — scanner data probe (read-only)

Operator, after the Signal8 scanner review: "do we have access to that
data". Two read-only paper-run scenarios on the paper host (`scan-data-probe`,
paper-run branch), after hours, Monday 2026-12-07. GETs only; no order, no
core-api call.

## Massive (current key)

| Endpoint | Result |
| --- | --- |
| `/stocks/v1/short-interest?settlement_date=2026-11-13&limit=50000` | 200, 22,533 rows in one page (ticker, short_interest, avg_daily_volume, days_to_cover). Latest settlement 2026-11-13. |
| `/stocks/v1/short-interest?ticker=…` | AAPL 143,471,087 (2.8 days), GME 41,054,446 (6.87), SOXL 49,486,674 (1.0), FFAI 4,977,063 (2.85), all 2026-11-13 |
| `/stocks/vX/float?limit=5000` | 200, 5,000 rows, `next_url` present (about three pages for the market) |
| `/stocks/vX/float?ticker=…` | AAPL 14,585,423,492 (99.9%, 2026-10-17); GME 406,173,749 (80.5%, 2026-11-06); FFAI 344,182,159 (99.4%, **2026-06-17**); SOXL **no row** |
| `/stocks/v1/short-volume?ticker=SOXL` | 200, 2026-12-07 row |
| Rate limit | `x-ratelimit-limit: 100000000;w=60`, 20,000,000 drawn per call on float, short interest and short volume: 5 calls a minute (the first run's sixth call returned 429). `/v3/reference/tickers/{t}` carried no rate-limit header and was not refused. |

FFAI's float is about 27 times what Signal8 shows (12.7M) and what its
$0.13 price and $1.8M market cap imply: Massive's figure looks older than a
reverse split.

## Nasdaq Trader halts RSS

`https://www.nasdaqtrader.com/rss.aspx?feed=tradehalts`: 200, 209 items;
symbols include VEEA, FRSX and AGXI, all shown halted or resumed on
Signal8's board the same afternoon.

## Alpaca stream

Not probed. Alpaca's docs: one connection per endpoint for most
subscriptions, 406 "connection limit exceeded" on another; feed-handlers
holds the SIP stock connection. The paper-run pod's curl (8.10.1) has no
WebSocket support either. A whole-market `statuses`/`lulds`/`bars`
subscription is a change to feed-handlers, deferred (DECISIONS 46).
