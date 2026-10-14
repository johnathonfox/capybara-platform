# `F-27`: the gap gate values shares already held at the market, not at a new order's limit

**Date:** 2026-10-14, 13:43 and 14:00 ET, regular session.
**Host:** `capybara-paper` (devbox overlay), Alpaca **paper** account.
**Builds:** before, core-api `1495476` (main, without F-27); after, `9cd5c4b`
(deployed 13:57 ET; it carries `2d686d7`, the F-27 change).
**Driver:** this session, through the `paper-run` job, scenario `f27`
(`deploy/runners/paper-run/f27.sh`), as the service principal through
core-api's own routes. Runs:
[38608955913](https://github.com/johnathonfox/capybara-platform/actions/runs/38608955913)
(before) and
[38611512424](https://github.com/johnathonfox/capybara-platform/actions/runs/38611512424)
(after).

## What the fix does

The gate judges the position an order leaves behind. Before F-27 it priced
that whole position at the ORDER's price, which for a limit order is the
limit. So a buy limit far under the bid made the shares already held look
cheap.

`gap_gate::price_position` now splits the result in two:
- **the held shares the order keeps**, valued at the market (the quote's
  higher side, else a current bar);
- **the order's own shares**, valued at its limit.

A market order is valued exactly as before.

## How the scenario is built

1. A SOXL long worth about 75% of the gap budget is built with
   dollar-sized buys. Those are not gap-checked (`NoSize`, BACKLOG `F-29`).
2. A bot buy limit is sent at half the bid. Its size is chosen so that the
   two pricings disagree: priced the old way the whole result is well inside
   the budget, and valued the F-27 way it is well over it.

SOXL's statistic is p1 −13.64% (750 gaps). Equity is about 117,730, so the
budget is 5% ≈ 5,886.

## What was observed

| | Before (`1495476`) | After (`9cd5c4b`) |
|---|---|---|
| Held (budget used, view's own price) | 291.07 SOXL, 0.7498 | 292.57 SOXL, 0.7500 |
| Order | buy 311 @ limit 55.69 (bid 111.37) | buy 313 @ limit 55.10 (bid 110.20) |
| Budget used, whole result at the limit | 0.7755 | 0.7760 |
| Budget used, held at the market | 1.1504 | 1.1511 |
| **core-api** | **202, placed** (rested `new`, cancelled by teardown) | **422** `overnight_gap_exceeds_daily_kill` |

The after-fix refusal, verbatim:

> 313 SOXL.US would carry overnight gap risk of 6750.4172… against a
> daily-loss budget of 5886.360, priced at 55.10 (limit); the 292.571940806
> held at 110.23 (quote)

Recomputed from those figures: (292.5719 × 110.23 + 313 × 55.10) × 13.638% =
49,496.5 × 0.13638 = 6,750.4. The gate's own quote read gave 110.23 as the
higher side.

The position frames were printed with their sha256 (`f27-position`
`37d923b9…` before, `adc651bd…` after). They are not stored as fixtures:
nothing new parses them.

## What is not shown live

**The degraded branch:** a held part with no current market price, valued
at the limit as before and counted
`overnight_gap_degraded{reason="held_priced_at_order_price"}`. A SIP quote is
always current here in the regular session. It is covered by the unit
`held_shares_fall_back_to_the_bar_then_to_the_order_price`.

`order_submissions` holds the dollar buys and the before run's placed limit,
all `submitted`. The after run's refusal is answered before write-ahead, so
it has no row, as for every gap-gate refusal.

Account left flat after both runs: 0 positions, 0 open orders.
