# `F-28`: an order that reduces an over-budget position passes the gap gate

**Date:** 2026-10-14, 10:21 and 10:36 ET, regular session.
**Host:** `capybara-paper` (devbox overlay), Alpaca **paper** account.
**Driver:** this session, through the `paper-run` job, scenario `f28`
(`deploy/runners/paper-run/f28.sh`), as the service principal through
core-api's own routes.

| Run | Build | Question |
|---|---|---|
| [38579730543](https://github.com/johnathonfox/capybara-platform/actions/runs/38579730543) | core-api `dba74bd` | before the fix: does a reducing sell get refused? |
| [38582021737](https://github.com/johnathonfox/capybara-platform/actions/runs/38582021737) | core-api `8652eb7` | after the fix: is it placed and counted? |

## The scenario

**Why the build uses dollar-sized orders.** A service principal cannot reach
an over-budget position with qty-sized orders: the gate refuses whichever
step crosses the budget. Dollar-sized buys are not checked by the gate
(`NoSize`, operator decision 2026-10-10, BACKLOG `F-29`). So the scenario:
1. Bought SOXL with market orders of $24,000 each (under the $25,000
   `max_notional`) until `GET /risk/overnight-gap/positions` read `breach`.
   Two buys did it each time.
2. Sent a qty BUY of 1, which adds to the position (control).
3. Sent a qty SELL of 5, which reduces it (`F-28`).

SOXL's statistic: p1 −13.64%, p99 +13.94%, 750 gaps. The budget is 5% of
equity.

## Before the fix (`dba74bd`)

| Step | Result |
|---|---|
| 2 × $24,000 buys | 404.67 SOXL. Worst case **6,554.32** against a budget of **5,898.73**: `breach` |
| Control: buy 1 | **422** "overnight_gap_exceeds_daily_kill: 1 SOXL.US would carry overnight gap risk of 6553.92… against a daily-loss budget of 5898.8270, priced at 118.46 (quote)" |
| **Sell 5** | **422** "overnight_gap_exceeds_daily_kill: 5 SOXL.US would carry overnight gap risk of 6456.99… against a daily-loss budget of 5895.2865, priced at 118.46 (quote)" |

`overnight_gap_refused_total{reason="Breach"}` read 0 before the control, 1
after it, and 2 after the sell.

An earlier attempt,
[38579367026](https://github.com/johnathonfox/capybara-platform/actions/runs/38579367026),
stopped after one buy. That was a scenario bug: `lib.sh`'s `wait_status`
counts down a global `n`, which reset the scenario's loop (fixed in
`0edabea`). It closed that buy and left the account flat.

**`F-28` reproduced on paper.** The sell would have left 399.67 shares, less
than the 404.67 held, and it was refused like an entry. The refused orders
have no `order_submissions` row; only the two buys do.

## After the fix (`8652eb7`, deployed 10:34 ET)

| Step | Result |
|---|---|
| 2 × $24,000 buys | 405.12 SOXL. Worst case **6,520.79** against a budget of **5,889.58**: `breach` |
| Control: buy 1 | **422** "… 1 SOXL.US would carry overnight gap risk of 6554.06… against a daily-loss budget of 5889.5780, priced at 118.33 (quote)" |
| **Sell 5** | **202**; filled |
| core-api, 14:36:45Z | **WARN** "order reduces a position already over the overnight gap budget; allowed": `side` sell, `qty` 5, `worst_case` 6457.23, `budget` 5888.565, `price` 118.33, `price_source` quote |
| Gap view after | 400.12 SOXL, worst case 6,440.32: still `breach`. The verdict is about the remainder, and the fix does not change it. |

The two counters:
- **`overnight_gap_refused_total{reason="Breach"}`:** 0, then 1 after the
  control, then still 1 after the sell. The control is still refused, and
  the sell is not counted as refused.
- **`overnight_gap_breach_allowed_total{reason="reduces_position"}`:** 0,
  then 1.

`order_submissions` holds the two buys and the sell, each `submitted`.

## What the paper runs do not show

The integration test covers these
(`services/core-api/tests/gap_gate_it.rs`,
`a_reducing_sell_of_an_over_budget_long_is_placed_and_counted`):
- **A flip is still judged like an entry.** It is refused when the new short
  breaches on the upside tail, even when the short is smaller than the long
  it replaces.
- **The operator's trim is counted the same way.**

On paper, a flip of an over-budget SOXL long needs a short of about $43k. An
order that size is over the $25k `max_notional`, so it would never be
placed, gate or no gate.

## Noted, not a defect of F-28

The refusal's text reads "5 SOXL.US would carry overnight gap risk of…". It
names the ORDER's quantity, while the figure is the RESULTING position's. A
reader takes "5 SOXL.US" to be what carries the risk.

Account left flat: 0 positions, 0 open orders.
