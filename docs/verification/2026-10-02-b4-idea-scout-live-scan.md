# B4 idea-scout: live post-close scan and context loop

Run 2026-10-02 03:37–03:40 UTC (Thursday 2026-10-01, 23:37 ET) against the
**real vendors** (Alpaca paper/data with SIP, Massive, Finnhub, FRED) and a
local core-api. Branch `feat/b4-idea-scout`, stacked on B3 (#184), built
against the unpublished massive-rs 0.3 / finnhub-client-rs 0.2 branches via a
local patch. No credential was printed or logged.

**Result: PASS.** One scan of session 2026-10-01 covered the whole market and
posted 5 candidates; core-api inserted all 5. The context loop claimed each one,
gathered from all six sources without a failure, and stored contexts that
core-api accepted (status `ready`). The macro snapshot for the session holds
all six FRED series. **No order was placed.** The scout has no order path, and
the paper account was flat before and after (`GET /v2/positions` → `[]`,
`GET /v2/orders?status=open` → `[]`).

## Environment

Same throwaway containers as the T1 record (Postgres 16, Redis 7, Redpanda).
core-api on `127.0.0.1:8088` with `AUTH_ENABLED=true`, a throwaway
`BOT_SERVICE_TOKEN`, `SUBMIT_ENABLED=false`, `RECONCILE_ENABLED=false`.
idea-scout on `127.0.0.1:8095` with `IDEA_SCOUT_ENABLED=true`,
`IDEA_SCAN_AT_ET=17:00`, `IDEA_CONTEXT_POLL_SECS=15`, and everything else at
its default (top 5, shortlist 40, 80 bars, $1 floor, 500k avg volume, 50 bps
spread, 2-day earnings blackout, 7-day news window).

## The scan (`idea_scans`)

| universe | ranked | inserted |
|---|---|---|
| 12,583 | 30 | 5 |

Drops by reason: `not_equity_symbol` 378, `price_below_floor` 624,
`no_previous_close` 114, `below_shortlist` 11,427, `avg_volume_below_floor` 10,
`spread_too_wide` 6. No earnings or news drops among the names reached.

| symbol | rank_score | change % | spread bps | top mover |
|---|---|---|---|---|
| NXL | 37795.87 | +76.40 | 46.05 | yes |
| CTVA | 1272.05 | −83.81 | 46.84 | yes |
| SDEV | 1132.38 | +41.31 | 23.89 | yes |
| VEEA | 1119.97 | +59.91 | 28.13 | yes |
| FHTX | 312.32 | −18.21 | 34.66 | no |

As designed (v1's `_TOP_MOVER_BONUS`), movers that clear the filters outrank
everything else. NXL's score is mostly its 20-day volume ratio (×10 weight).
CTVA's −83.8% comes from the grouped closes as captured. It looks like a
corporate action (the announced Corteva separation would fit), but this run
did not verify that. The committee should see that, and does:
it is in the context's snapshot and bars.

## The contexts (`trade_idea_contexts`)

| symbol | as_of | reference_px | shortable | atr14 | earnings_in_days | payload bytes |
|---|---|---|---|---|---|---|
| VEEA | 2026-10-01 | 3.5999 | false | 0.874 | — | 17,780 |
| CTVA | 2026-10-01 | 12.81 | true | 6.793 | — | 19,328 |
| SDEV | 2026-10-01 | 3.66 | false | 0.476 | — | 19,819 |
| NXL | 2026-10-01 | 6.5003 | false | 1.067 | — | 17,334 |
| FHTX | 2026-10-01 | 2.89 | true | 0.384 | — | 18,683 |

`source_status` was `ok` for snapshot, daily bars, asset, earnings, news and
profile on all five. None of the five reports earnings in the 14-day calendar
window, so `earnings_in_days` is null (unknown, not "far away"). Payloads are
~18 KB against core-api's 512 KiB cap. The news headlines arrived cleaned and
capped under `news_untrusted`.

## Known gap seen live

The held-symbol pre-filter called `GET /positions` and got 404, because
`SUBMIT_ENABLED=false` leaves the submit router unmounted. The scout logged
it and carried on. That is the designed fallback: core-api re-checks held
names on insert (`held` / `held_unknown` drops). In deployment the submit
router is mounted.
