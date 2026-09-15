# `F-11` — overnight gap sizing: live paper verification

**Date:** 2026-09-04
**Account:** Alpaca **paper** `PA34F0YHZ7B7`
**Build:** local `core-api` at `98029dc`, against the k3d cluster's `trading`
and `marketdata` databases. Run locally rather than in-cluster because the k3d
deployment still carries the previous image; the code path exercised is the one
in the commits below.

## Statistics, from real bars

`tools/gap-stats` run over three years of `md_bars_1m` (2023-08-18 → 2026-09-04):

| instrument | gaps | p1 | p5 | p50 | `F-11`'s independent measurement (p1) |
|---|---|---|---|---|---|
| `SOXS.US` | 746 | **-14.38%** | -7.78 | -0.43 | -15.01% |
| `SOXL.US` | 746 | **-13.51%** | -7.38 | +0.49 | -14.44% |
| `MSFT.US` | 746 | **-3.00%** | -1.28 | +0.05 | -3.19% |
| `SPY.US` | 10 | -0.51 | -0.51 | +0.02 | -2.10% |
| `AAPL.US` | 10 | -0.03 | -0.03 | +0.18 | -4.48% |

The three deep-history instruments reproduce `F-11`'s figures, which were
measured independently over a **different window** (two years to 2026-08-20)
and a **different vendor series** (SIP daily bars, not 1m). Same distribution
from two directions is the check that matters.

`SPY` and `AAPL` have only 10 gaps in the local spine — below the 100-sample
floor — so they resolve to `Unknown(TooFewSamples)` rather than gating orders
on a handful of nights. That is the intended behaviour, and it is what test 3
below exercises.

## What was run

Equity at the time: **$32,307.71**, so the 5% daily-loss budget was
**$1,615.3855**.

| # | order | expected | result |
|---|---|---|---|
| 1 | `SOXL` buy 200 @ 100 (~$20,000) | **refused** | `422 overnight_gap_exceeds_daily_kill: 200 SOXL.US would carry overnight gap risk of 2702.14… against a daily-loss budget of 1615.3855` |
| 2 | `SOXL` buy 1 @ 60 | accepted | `202`, broker id `e19b1f66…`, **cancelled 204** |
| 3 | `SPY` buy 66 @ 300 (~$19,800) | accepted — `Unknown` | `202`, broker id `9350b237…`, **cancelled 204** |
| 4 | `BTC-USD.X` buy 19 @ 1000 (~$19,000) | accepted — `NotApplicable` | `202`, broker id `6e4f9787…`, **cancelled 204** |

Tests 1 and 3 are the pair that matters: **the same notional scale, opposite
outcomes**, decided only by whether the instrument has a measured distribution.

Test 2 is the regression that keeps the cap honest — a gate that refuses
everything is not a working gate.

An earlier pair of attempts at 5000 `SPY` and 50 `BTC` were rejected by the
**risk engine** for `exceeds_notional`, a different code entirely. That is
itself evidence: the gap check had already passed them through.

## The metric

After the run:

```
overnight_gap_unknown{reason="TooFewSamples"} 2
```

Exactly the two `SPY` attempts. Crypto did **not** increment it — it is
`NotApplicable`, a correct final answer, not an absence of one. The two states
are distinguishable in production, which is the whole point of the third value.

## Account state

Left as found. All four orders placed by this verification were cancelled
(`204` each) and none filled.

**The account is not flat, and that is not this verification's doing:** it
holds `SOXS` 23 @ 47.13 with one resting `SOXS` sell 23, both belonging to the
running bots in k3d. Nothing here opened, closed, or altered a position.

## Known gaps in this verification

- ~~**The operator-warned path was not exercised.**~~ **Closed 2026-09-11 —
  see the follow-up below.** (Original: `AUTH_ENABLED=false` supplies no
  principal, which fails closed and takes the refusal branch — the same posture
  `extended_hours` documents. Proving the operator branch needs an
  authenticated session, and the credentials for that were not available.)
- The k3d deployment still runs the previous image. Nothing in the cluster
  behaves differently until it is redeployed.
- `instrument_gap_stats` was created in the cluster's `marketdata` by applying
  the migration DDL directly, because the deployed consolidator predates it.
  A redeploy applies it properly; the table shape is identical.

## Follow-up 2026-09-11 — the operator-warned branch, live

Account: Alpaca **paper** (`PA34F0YHZ7B7`), k3d core-api (armed), after the
16:00 ET close. One order: `SOXL.US` buy 250, limit `60.00` (51% under the
last trade of 121.875, so it could not fill), `day`. Worst case
`250 × 60 × 13.5107%` = **2026.61** against 5% of equity ≈ **1606.4**: a
Breach by construction. SOXL's stat qualified (746 samples, 7 days old; the
gates are ≥100 samples and ≤30 days).

**A 202 alone would not prove the branch** — an `Unknown` verdict also lets an
operator order through. So the same order was sent twice, once per principal:

| Principal | Path | Result |
|---|---|---|
| bot (`BOT_SERVICE_TOKEN` bearer) | `POST /orders` direct | **422** `overnight_gap_exceeds_daily_kill: 250 SOXL.US would carry overnight gap risk of 2026.607… against a daily-loss budget of 1606.4020`. No `order_submissions` row. |
| operator (`capyop`, real session) | UI's own `/api/place_order…` server fn from the logged-in page, past `require_same_origin` and CSRF | **Placed** — broker `64a8fd8e-f966-4ae8-99f0-eb2ec0bee9b9`, `accepted`, 0 filled; row `submitted`/202 |

core-api, the other side of the proxy:

```
WARN operator order exceeds the overnight gap budget; allowed
     instrument_id=SOXL.US worst_case=2026.6071428571428571428571435 budget=1606.4680
```

The budget differs from the bot's by 7¢ because equity moved between the two
calls (a crypto position was marking). Both verdicts were Breach.

**Found on the way:** the first operator attempt used a `client_order_id` that
was not a UUID and was rejected `BadClientOrderId` — but the WARN above had
already fired for it (`20:03:33Z`). The gap check runs before id validation
(`submit/http.rs`), so a warning can be logged for an order that never goes
anywhere. Harmless (it is a log line, and the retry logged it again at
`20:03:52Z`), but a count of these warnings is not a count of warned orders.

Cleanup went through the UI's own `cancel_orders_for_instrument` server fn:
`Cancelled { canceled: 1, failed: 0 }`, broker `canceled`, `filled_qty 0`.

**Account state:** exactly as found — one `BTCUSD` position with its resting
protective `stop_limit`, both owned by the running k3d BTC bot and untouched.
Not flat, and not this verification's doing.
