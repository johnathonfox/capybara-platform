# `F-34` and `F-31`: an after-hours Close on a normal SIP book is priced and fills

**Date:** 2026-10-14, 16:37 ET, after-hours session.
**Host:** `capybara-paper` (devbox overlay), Alpaca **paper** account.
**Build:** core-api `a4c1abc`, started 20:05:08Z (16:05 ET) by main's CI deploy.
It carries `9cd5c4b` (the F-34 change) and the F-31 stub bound.
**Driver:** the operator. They opened 1 AAPL at the market at 15:55 ET and
clicked Close on it in the web-ui at 16:37 ET. This session then read the
result through the `paper-run` job's read-only scenario `f34-read`
([38633693531](https://github.com/johnathonfox/capybara-platform/actions/runs/38633693531)).
That scenario sends nothing.

## Why an operator was needed

An extended-hours Close belongs to the operator, or to a strategy that
declares extended sessions. The paper-run harness acts as a bare service
principal, so it cannot take that path, and this run needed the operator, as
PLAN's F-31 and F-34 items say.

## What was observed

The broker's frame of the Close (`f34-close`, sha256 `821f9c43…`):

| Field | Value |
|---|---|
| side, intent | sell, `sell_to_close` |
| qty | 1 |
| type, tif | `limit`, `day` |
| `extended_hours` | **true** |
| `limit_price` | **342.49** |
| submitted | 20:37:26.854Z (16:37 ET) |
| status | **filled** at 20:37:27.126Z, 0.27 s later |
| `filled_avg_price` | **343.00** |

**How the limit was priced.** A sell's extended limit is
`round(bid × (1 − 15 bps), 2)`. Only a bid of 343.00 gives 342.49:
343.00 × 0.9985 = 342.4855. It filled at 343.00, the bid.

The SIP quote 32 seconds later was 342.93 / 343.15, a spread of 6.4 bps.

The opening buy, for completeness: a market buy of 1, filled at 342.63 at
19:55:54Z, in the regular session.

**core-api's log** (`devbox-diagnostics`, run
[38633954707](https://github.com/johnathonfox/capybara-platform/actions/runs/38633954707))
holds every line since its 20:05:08Z start on `a4c1abc`. Past the boot lines
it has only sweep summaries. There is no `extended session: …` WARN, which
every unpriced reason logs, `stale_quote` included. A priced extended close
logs nothing.

## What this shows

- **`F-34`'s age bound lets a normal after-hours touch through.** The quote
  the Close read was current. It was priced, not refused `stale_quote`, and
  the order went out as an extended-hours limit, as before the change.
- **A priced Close writes no rejection.** `GET /orders/rejections` still
  lists 8 rows. The newest, id 8, is an earlier harness run's `marketable` buy.
  F-34's rejection row is only for a Close that could not be priced.
- **`F-31`'s stub bound leaves a normal book alone.** A 6-bps SIP book is far
  inside `CLOSE_EXTENDED_MAX_SPREAD_BPS` (500). The limit was the usual 15 bps
  through the bid, and it filled. This is the paper item PLAN set for F-31.

## What is not shown live

**F-34's refusing half.** That is a touch older than 300 s refused as
`stale_quote`, with its `order_rejections` row in the Rejected tab. It cannot
be forced on AAPL, whose SIP quote is never minutes old in this session.
`close_extended_it` covers it: the captured SIP frame, served days old,
refuses the close after one quote read and nothing else, and the refusal is
listed with its echo.

**F-31's refusing half.** A stub side cannot be forced on the SIP tape. The
IEX golden frame covers it.

**PLAN's "No unannounced market close" item.** That is the confirm's
"extended-hours limit" wording and a same-key resend answering
`duplicate: true`. Neither was checked here: this session saw only broker and
core-api reads, not the confirm.

Account left flat: 0 positions, 0 open orders.
