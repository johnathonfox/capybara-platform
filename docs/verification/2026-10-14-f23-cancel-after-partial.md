# `F-23`: a cancel after a partial fill counts in realized P&L

**Date:** 2026-10-14, 12:33–12:46 ET, regular session.
**Host:** `capybara-paper` (devbox overlay), Alpaca **paper** account.
**Build:** core-api `7709032` and then `25a477a`. Both carry `6201335`, the
F-23 change.
**Driver:** this session, through the `paper-run` job, scenario `f23`
(`deploy/runners/paper-run/f23.sh`), as the service principal through
core-api's own routes. Two runs:
[38598781633](https://github.com/johnathonfox/capybara-platform/actions/runs/38598781633)
and [38600692631](https://github.com/johnathonfox/capybara-platform/actions/runs/38600692631).

## What the fix does

`leaderboard::fetch_fills` reads every order that moved shares, whatever its
final status. A cancelled or expired order with shares filled is in the FIFO
book. It is placed at its newest `fill` / `partial_fill` event, not at the
cancel. Before the fix, only `FILLED` rows were read, so such an order was
missing. The close that matched it then FIFO-matched some other lot, or none,
and its strategy had no realized row.

## How a partial was reached

A partial fill cannot be asked for: Alpaca paper fills an eligible order "in
part for a random size 10% of the time". core-api refuses a buy limit at or
through the ask (risk marketability), so each attempt:
1. rests a buy limit for 5 AAPL at the bid, tagged with its own strategy id,
   version 1;
2. polls each second, and cancels the moment it reads `partially_filled`;
3. if the order filled in full instead, closes it and tries again.

## What was observed

**Run 38600692631, attempt 2** (the clean run):

| Step | Broker truth |
|---|---|
| Buy limit 5 @ 344.51, strategy `pf23-1791996333-2` v1 | filled 4 @ 344.5 at 16:45:44.015Z, then **`canceled`** at 16:45:44.595Z |
| Close (core-api `POST /positions/AAPL.US/close`, untagged) | market sell 4, filled @ 344.44 at 16:45:47.774Z |

`GET /strategies/pf23-1791996333-2/pnl` answered:

```json
{"id":"pf23-1791996333-2","attributed":true,"realized_pnl_total":"-0.24",
 "by_version":[{"version":1,"realized_pnl":"-0.24"}],"handovers":0,
 "filled_orders_not_counted":0}
```

- **−0.24 is the broker's own figure, to the cent:** (344.44 − 344.5) × 4.
- **The row exists only because the cancelled order is read.** The route
  answers no row for a version with no closed lot. Without F-23 the order is
  `CANCELED` and absent, so the untagged close would have opened a short.
- `filled_orders_not_counted` is 0: every fill on the account has a price and
  a side.

**Run 38598781633, attempt 4**, an earlier catch:
- filled 3 of 5 @ 344.9, then cancelled; closed 3 @ 344.9;
- the route answered v1 `"0"`, which is correct;
- the scenario still FAILED, because its own parse of the close's price read
  the list answer's `[` and came up empty. Fixed in `8165a53`; the second run
  is the one recorded above.

Order frames were printed with their sha256 (`f23-partial-canceled`
`e8fcfac0…` in the clean run). They are not stored as fixtures: F-23
changes a ledger query, and parses no broker frame.

## What paper does not show

**The ordering half.** The order's fill time (16:45:44.015) and its cancel
time (16:45:44.595) both precede the close, so this run cannot tell which one
the book used. `strategy_pnl_db_it::a_cancel_after_a_partial_fill_is_counted_at_its_fill_time`
places a close between the two. It fails if the book orders by the cancel.

`/leaderboard` lists only registered strategies, so these throwaway ids do
not appear in it.

`order_submissions` holds every attempt's key, `submitted`. Account left
flat: 0 positions, 0 open orders.
