# `F-30` and `F-32`: the size cap prices at the market, plus S18's order-path items

**Date:** 2026-10-12, 15:07:17–15:07:42 ET, regular session.
**Host:** `capybara-paper` (devbox overlay), Alpaca **paper** account.
**Build:** core-api `ghcr.io/johnathonfox/capybara-core-api:ec69c4d7a3eca23150949693f202f3830d4aa2e6`,
as reported by the run's guard (the deployment's image).
**Driver:** this session, through the `paper-run` job on the host's runner
(`deploy/runners/paper-run.sh`, operator-approved 2026-10-12). Run
[38295506314](https://github.com/johnathonfox/capybara-platform/actions/runs/38295506314),
scenarios `f30-s18` and `f32`. Orders go through core-api's own `POST /orders`
and `/positions/{id}/close` as the **service principal** (BOT_SERVICE_TOKEN).
Broker state is read from the paper API. The pod refused to send anything
unless the account was flat and the market open.

## F-30: a market buy is sized at the quote's higher side

| ET | Request | Quote (SIP) | Answer |
|---|---|---|---|
| 15:07:18 | AAPL buy market 80, day | 340.01 / 340.04 | **422** `exceeds_notional`: "estimated notional 27203.20 (80 at 340.04) exceeds max 25000" |

- **The figure is the ask, not the mid:** 80 × 340.04 = 27,203.20. The mid
  would have read 27,202.00.
- **Nothing reached the broker:** `orders:by_client_order_id` found nothing.
- **The `order_submissions` row** for the key reads `rejected`, the
  risk-rejection audit row.

## S18: the order path on the SIP quote

| ET | Request | Quote (SIP) | Answer |
|---|---|---|---|
| 15:07:19 | AAPL buy limit 1 @ 340.09 (ask + 0.05) | 340.01 / 340.04 | **422** `marketable`: "plain buy limit 340.09 is immediately marketable vs touch 340.01/340.04" |
| 15:07:22 | AAPL buy market 1 | | **202**; filled 1 @ 340.04 at 15:07:23 |
| 15:07:24 | `POST /positions/AAPL.US/close` | | **202**; the close filled, and the account read flat |

The refusal quotes the SIP touch it judged, which is the S18b pin doing its job.

## F-32: a sell limit below the market is sized at the market

| ET | Request | Quote (SIP) | Answer |
|---|---|---|---|
| 15:07:32 | AAPL sell stop-limit 100, stop 310.02 (bid − 30), limit 1.00, day | 340.02 / 340.04 | **422** `exceeds_notional`: "estimated notional 34004.00 (100 at 340.04) exceeds max 25000" |
| 15:07:33 | control: AAPL sell limit 1 @ 390.04 (ask + 50) | 340.02 / 340.04 | **202**; rested `new` at the broker |
| 15:07:36 | `POST /positions/AAPL.US/cancel-orders` | | **200** `canceled: 1`; the order read `canceled` |

- **Before F-32,** the stop-limit would have been estimated at its 1.00 limit
  (100 × 1.00 = 100) and placed.
- **Now it is estimated at the market,** 100 × 340.04, and refused. Nothing
  reached the broker.
- **A sell limit above the market keeps its own limit** (the control), so a
  normal resting sell is unaffected.

## Harness note

The teardown's `cancel-orders` after the S18 close answered
`canceled: 0, failed: 1`: it tried to cancel the close that had just filled
(Alpaca 42210000, "already filled"). That was harmless. Since `bff4535` the
teardown cancels only when an order rests.

Account left flat: 0 positions, 0 open orders.
