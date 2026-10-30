# The week's idea trades on the paper host, 2026-10-26 to 10-30

**Asked:** the operator, 2026-10-26: "i placed most of the orders, even ones
i disagree with. lets check on them later in the week to see how they do."

**Run:** paper-run `week-review`, run 41126338415, 2026-10-30 20:5xZ.
Read-only: core-api `GET /ideas?status=submitted`, `/settings/idea_daily_scan`
and `/ideas/scans/latest`, then the broker's `GET /v2/orders` (with legs),
`/v2/account/activities/FILL`, `/v2/positions` and `/v2/account`. Nothing was
sent or cancelled.

## The trades

Every order was a DAY bracket. A leg the broker expires at the close is
re-armed the next morning (08:00Z) as a GTC stop only. So a filled position
keeps its stop past day 1, but not its target.

| Idea (10-26 unless noted) | Plan (entry / stop / target) | Entry | Exit | P&L |
|---|---|---|---|---|
| VG long, scan | 13.50 / 12.90 / 14.80, 74 sh | not filled; expired 10-26 close | — | 0 |
| PHM long, scan | 119.30 / 116.40 / 125.00, 8 sh | not filled; expired | — | 0 |
| CBRE short, scan | 127.00 / 131.60 / 118.50, 7 sh | not filled; expired | — | 0 |
| AMT long, scan | 187.00 / 182.80 / 196.00, 5 sh | not filled; expired | — | 0 |
| HWM short, scan | 193.00 / 199.50 / 178.00, 5 sh | 193.37 avg, 10-26 15:05Z | **stop** 199.91, 10-29 13:51Z (earnings day, before the open's first minutes) | **−$32.69** |
| INTC short, ad hoc | 89.00 / 92.60 / 82.50, 11 sh | 89.04 avg, 10-26 14:52Z | **stop** 92.75, 10-27 13:33Z (the open) | **−$40.84** |
| SOFI long, ad hoc 10-27 | 16.15 / 15.65 / 17.20, 61 sh | not filled; expired 10-28 close | — | 0 |
| SOFI long, ad hoc 10-28 (DECISIONS 27 check) | 16.60 / 16.10 / 17.90, 602 sh | not filled; expired 10-28 close | — | 0 |

**Realized from idea trades: −$73.53.** Two of the eight filled: both
shorts, both stopped. No target was reached and no idea position is open.

The account's other activity this week (AAPL, AMTD, BRZE on 10-30 near 18:58Z)
is the operator's own, not from an idea. BRZE long 1 is still open under a
GTC stop at 43.94.

## Against the committee and the earnings calendar (F-47)

- **AMT** (reported 10-27 before the open; it should have been blacked out on
  a whole calendar) never filled, so the miss cost nothing.
- **HWM** read `EarningsUnknown` on the capped calendar. It reported 10-29
  before the open and was stopped out that morning at 199.91, 0.41 past the
  199.50 stop.
  - A whole calendar would have flagged `EarningsWithinHorizon` (3 trading
    days into a 10-day hold).
  - It would not have dropped it: the blackout is 2 days.
  - The report landed on the stop's side of the trade.
- **INTC** read `EarningsUnknown`. It reports 10-29 after the close and was
  stopped 10-27 at the open, two days before the report, so earnings were
  not the cause.

## The daily scan and the live gate's days

- **The pause:**
  - **Paused** 10-26 14:44Z by the operator.
  - **Resumed** 10-28 16:58:57Z (`set_by` the operator, `source: admin`), after
    that day's 08:30 ET slot, so the pause covered 10-27 and 10-28: no
    scan.
  - The latest scan ran 10-30 12:30Z (session 10-29): 15 ranked, 5 posted.
    Its ideas: 4 expired unjudged-or-unloaded, 1 rejected. None submitted.
  - Whether a 10-29 scan ran was not read here.
- **DECISIONS 27** deployed 10-28 16:43Z, so every scan from 10-29 on skips
  reports already out. That is a funnel change mid-gate.
- **The gate's five days**, under the runbook's pause rule (a skipped day
  moves the window later):
  - day 1 is 10-26, on the capped calendar; whether it counts is still the
    operator's call;
  - 10-27 and 10-28 do not count;
  - the window runs on from 10-29.
