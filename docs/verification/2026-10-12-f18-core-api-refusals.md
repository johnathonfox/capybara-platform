# `F-18`: core-api refuses the shapes the ticket refuses, on paper

**Date:** 2026-10-12, 15:13:20–15:13:40 ET, regular session.
**Host:** `capybara-paper` (devbox overlay), Alpaca **paper** account.
**Build:** core-api `ghcr.io/johnathonfox/capybara-core-api:ec69c4d7a3eca23150949693f202f3830d4aa2e6`.
**Driver:** this session, through the `paper-run` job (scenario `f18`, run
[38296148581](https://github.com/johnathonfox/capybara-platform/actions/runs/38296148581)).
Every request is a direct `POST /orders` as the service principal, not the
ticket, which refuses these shapes first. This is PLAN's "F-18 live paper
checks".

| ET | Request | Answer |
|---|---|---|
| 15:13:21 | BTC-USD.X sell market 0.001 with `protective_stop_px` 1000 | **400** "protective_stop_px is refused on a crypto sell: crypto cannot be short, so the protective order would buy back what was sold" |
| 15:13:21 | AAPL buy limit 1 @ 320.03 with `protective_stop_px` 330.03 | **400** "protective_stop_px 330.03 is on the wrong side of the buy entry 320.03" |
| 15:13:22 | AAPL bracket buy market, qty 1.5 | **422** `fractional_order_class`: "order_class bracket needs a whole-share qty, got 1.5" |
| 15:13:22 | BTC-USD.X bracket buy market 0.001 | **422** `crypto_order_class`: "the broker refuses order_class bracket on crypto; a crypto buy is protected with protective_stop_px instead" |
| 15:13:23 | AAPL buy market 2 | **202**; filled |
| 15:13:25 | AAPL sell market 1 with `protective_stop_px` 320.03 (trims the long) | **202**; filled. core-api WARN at 15:13:28: "post-fill protection skipped: the broker position is on the opposite side of this entry, so a protective order would add to it" (`position_qty` 1, `entry_side` sell). No AAPL order rested afterwards |
| 15:13:30 | `POST /positions/AAPL.US/close` for the remaining share | **202**; filled |

- The two 400s are refused before any write-ahead.
- The two 422s are risk rejections with `order_submissions` rows reading
  `rejected`.
- **A trim with a post-fill stop places no protective order.** One would have
  added to the remaining long rather than protected it, which is what the
  skip prevents.

**Harness note:** the teardown read the scenario's own close as still open,
cancelled it, and closed again. That was a race with the fill: the account
ended flat with no extra position. Waiting for the close to fill before
teardown removes it.

Account left flat: 0 positions, 0 open orders.
