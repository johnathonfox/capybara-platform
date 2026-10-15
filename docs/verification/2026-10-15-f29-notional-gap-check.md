# `F-29`: a bot's dollar-sized buy is overnight-gap-checked at notional / price

**Date:** 2026-10-15, 09:37 ET, regular session.
**Host:** `capybara-paper` (devbox overlay), Alpaca **paper** account.
**Build:** core-api `d2ae466` (main's deploy of PR #236, ended 13:07:15Z; the
same code as `b56def3`, deployed at 12:58Z).
**Driver:** this session, through the `paper-run` job, scenario `f29`
(`deploy/runners/paper-run/f29.sh`), as the service principal through
core-api's own routes. Run
[38744285239](https://github.com/johnathonfox/capybara-platform/actions/runs/38744285239).

**Verdict: verified.** A dollar-sized buy that would take SOXL past the
overnight-gap budget is refused before it reaches the broker. One within
budget is priced at the quote and placed. Before the fix both were placed
unchecked.

## Before the fix (on record)

`docs/verification/2026-10-14-f28-reducing-orders.md`: two $24,000 market
buys of SOXL from the service principal, each `NoSize` to the gate, were
both placed. Together they reached a worst case of 6,554.32 against a budget
of 5,898.73 (`breach`). That run built its over-budget long this way on
purpose, because a dollar-sized buy was the only unchecked path.

## The scenario

From SOXL's statistic and the account's equity:
- p1 −13.638%; equity 117,711.18; the budget is 5% of it, **5,885.56**.
- **T = 43,155.05**: the dollars of SOXL that reach the budget.

Three market buys, sized in dollars (`notional`), each tagged
`strategy_id: paper-run`:

| Step | Notional | Result |
|---|---|---|
| A, from flat | 53,943.81 (1.25 T) | **422** "overnight_gap_exceeds_daily_kill: $53943.81 SOXL.US would carry overnight gap risk of 7356.948… against a daily-loss budget of 5885.5590, priced at 98.16 (quote)" |
| B, from flat | 24,000.00 | **202**, filled: 245.5995702 SOXL at 97.72 |
| C, beside B | 24,000.00 | **422** "overnight_gap_exceeds_daily_kill: $24000.00 SOXL.US would carry overnight gap risk of 6548.999… against a daily-loss budget of 5886.3570, priced at 97.8 (quote)" |

**The arithmetic checks:**
- **A:** 53,943.81 / 98.16 = 549.55 shares; × 98.16 × 13.638% = 7,356.9.
- **C:** the held 245.60 shares at the market (`F-27`) plus 24,000 / 97.8 =
  245.40 new ones. That is 491.0 shares × 97.8 × 13.638% = 6,549.0.

A and C name their dollars, as the fix intends.

**The gap view after B** (`GET /risk/overnight-gap/positions`): SOXL
245.5996 at 97.48 (`last_1m_bar`), `within_budget`. So B was placed because
it was within budget, not because it went unchecked.

**The counters** (core-api `/metrics`, read before A and after each step):

| | before | after A | after B | after C |
|---|---|---|---|---|
| `overnight_gap_refused_total{reason="Breach"}` | 0 | 1 | 1 | 2 |
| `overnight_gap_unknown{reason="NoSize"}` | 0 | 0 | 0 | 0 |
| `overnight_gap_priced_total{source="quote"}` | 0 | 1 | 2 | 3 |

- `NoSize` stays at 0: no dollar-sized order now goes unsized.
- Each of the three was priced at the quote.

`order_submissions` holds B's key alone, `submitted`. A refused order is
sent nowhere and leaves no row, as in `F-28`'s record.

## What paper does not show

The operator's dollar-sized buy over budget is warned and placed, not
refused. `gap_gate_it` covers it
(`the_operators_notional_buy_over_budget_is_placed`), along with an
unpriceable notional (`an_unpriceable_notional_buy_is_no_price_not_no_size`).

Teardown closed SOXL through `POST /positions/SOXL.US/close`.

Account left flat: 0 positions, 0 open orders.
