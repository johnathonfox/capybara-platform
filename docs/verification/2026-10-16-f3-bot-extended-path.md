# `F-3`: a bot's after-hours entry and exit, end to end, on paper

**Date:** 2026-10-16, 16:30 ET, after-hours session.
**Host:** `capybara-paper` (devbox overlay), Alpaca **paper** account.
**Build:** core-api `9905225` (main after PR #239), deployed about 16:54Z.
**Driver:** paper-run scenario `f3`
([38962705047](https://github.com/johnathonfox/capybara-platform/actions/runs/38962705047)),
acting as bot-runtime does: the service principal, through core-api's own
routes. Trigger commit `4e1736f` on `paper-run` (main's tree plus `RUN=f3`).

## What authorized it

- `soxl-us-c48c` v2 (`schedule.sessions: extended`) was active. The operator
  activated it at 02:44:48Z, and f3's own read returned
  `{"id":"soxl-us-c48c","version":2}`.
- Its runner's heartbeat at 20:22:45Z reported v2.
- core-api's session read said `after_hours` (broker phase `post`).
- The broker clock read 16:30:23 ET, market closed.

**The run was SOXL-scoped, by the operator's choice** (`FLAT_SCOPE=SOXL`,
2026-10-16). Preflight required only SOXL flat; other positions were neither
a blocker nor touched. At the start the account held 34 AAPL from the
`aapl-us-f1fd` bot (entered 17:16Z). That position was guarded by its own GTC
stop at 325.91, placed 20:00:55Z.

## Item 1: the entry, a marketable extended limit with its stop placed after the fill

The request was a market buy of 1 SOXL with `protective_stop_px` 86.71 (the
bid × 0.92, the spec's 8% stop). That is the PostFill shape
`sink::entry_protection` picks out of hours. core-api answered **202**.

The broker's frame of the entry (`f3-entry-order`, sha256 `faa276a2…`):

| Field | Value |
|---|---|
| type, tif | `limit`, `day` (expires 2026-10-17T00:00Z, the end of after-hours) |
| `extended_hours` | **true** |
| `limit_price` | **94.42** |
| intent | `buy_to_open` |
| created | 20:30:24.935Z |

**How the limit was priced.** The SIP quote at 20:30:23.58Z was 94.25 /
94.28. A buy's extended limit is `round(ask × (1 + 15 bps), 2)`:
94.28 × 1.0015 = 94.4214, which rounds to 94.42. core-api logged
"extended session: routing a market order as a marketable limit" with
`limit_price` 94.42 at 20:30:23.77Z.

**The stop came after the fill** (`f3-postfill-stop`, sha256 `e48b23f3…`):
- A standalone `stop`, sell, `gtc`, `stop_price` **86.71**, `extended_hours`
  false.
- Client id `…-prot-0`, created 20:30:25.961Z, about one second after the
  entry was created. Alpaca accepted it out of hours (status `accepted`).
- core-api logged "protective stop placed" at 20:30:26.000Z.
- `GET /positions/protection?fresh=1` then read SOXL `protected`: 1 covered
  by that stop, 0 uncovered.

## The exit, a bot's close sent as an extended limit

`POST /positions/SOXL.US/close`, with no `cancel_resting`, as an equity bot's
exit sends it. core-api answered **202**. The core-api log, in order:

| Time (Z) | Line |
|---|---|
| 20:30:28.705 | "position is fully reserved by a resting order; cancelling it before closing" (ledger 1) |
| 20:30:29.308 | "protective stop cancelled; position re-armed for the sweep" (`rearmed` 1) |
| 20:30:29.308 | "pre-close cancel done" (canceled 1, failed 0) |
| 20:30:29.336 | "an order ended on an instrument that may want protection; sweeping it now" (the stop's cancel) |
| 20:30:30.814, 20:30:31.418 | "instrument busy (a close, panic or placement holds it); retrying next pass": the sweep did not put a stop back under the closing order |

The broker's frame of the exit (`f3-exit-1`, sha256 `ca8877b2…`):

| Field | Value |
|---|---|
| type, tif | `limit`, `day` |
| `extended_hours` | **true** |
| `limit_price` | **94.12** |
| intent | `sell_to_close` |
| submitted | 20:30:33.793Z |
| status | **filled** at 20:30:34.019Z, 0.23 s later |
| `filled_avg_price` | **94.27** |

A sell's extended limit is `round(bid × (1 − 15 bps), 2)`. A limit of 94.12
means a bid of 94.26 at 20:30:33, one cent above the quote read ten seconds
earlier. The bid at exit time was not printed.

## Branches

- **Entry:** it filled. The expiry branch, where a stale bot entry is
  cancelled by id (`ours > 0`), **did not run**.
- **Exit:** it filled on the first attempt. f3 printed "OUTCOME every exit
  filled; the miss branch did not run". The reclaim and re-arm after a missed
  exit **did not run**.

A bot's extended price is at or through the touch by design, so neither miss
can be asked for. Both stay unproven live.

## End state

- **SOXL:** left flat, with no position and no open order.
- **The rest of the account, as the run printed it, untouched:** 34 AAPL
  (avg 342.78, `qty_available` 0). It is held by the `aapl-us-f1fd` bot and
  guarded by its own GTC stop at 325.91. core-api's protection read at
  20:30:26Z reported it `protected`. This run sent nothing for AAPL.
- `order_submissions` holds the run's two keys (`capy-0a8e1eac…` for the
  entry, `capy-487245c1…` for the exit), both `submitted`.
- `RESULT failures=0`.

## What this closes, and what it does not

- **Item 1 of `F-3`'s bot half: verified live.** A bot's market entry out of
  hours went as a marketable extended limit, TIF day, and filled. Its
  PostFill stop was placed about a second after the fill and accepted out of
  hours.
- **The bot's exit path: verified live.**
  - The close found the share reserved by its stop and cancelled it.
  - It re-armed the position for the sweep.
  - The sweep held off while the close owned the instrument.
  - The exit went as an extended limit and filled.
- **Items 2 and 3 were not exercised:** the expiry sweep cancelling a stale
  bot order by id, and the reclaim and re-arm after a missed exit. Both need
  a miss, and nothing missed.

Account: SOXL left flat (0 positions, 0 open orders in SOXL). The AAPL bot's
position was left as found.
