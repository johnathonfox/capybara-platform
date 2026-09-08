# F-3 slice 4 — extended-hours execution, live in a real session

**2026-09-08, 16:13–16:22 ET (20:13–20:22 UTC), after-hours session.**
Alpaca **paper** account `PA34F0YHZ7B7`, equity $32,282.61. Driven through the
platform's own order path on the armed k3d stack — `POST /orders` → risk →
Alpaca — as an authenticated operator (`capyop`, role `admin`), never by
calling the broker directly.

Closes the "never verified live" half of `R4`. `grep -rl extended
docs/verification/` returned nothing before this file: every extended-hours
claim in the repo was a claim about code.

## Rig

- k3d (`k3d-capybara`), the ONE armed stack. Deliberately not a second local
  core-api: two armed stacks on one broker account is the collision the devbox
  overlay documents.
- `SUBMIT_ENABLED`, `BROKER_STREAM_ENABLED`, `RECONCILE_ENABLED`,
  `ALPACA_CRYPTO_ENABLED` all true. Reconcile interval ~61s observed.
- core-api image `tilt-2e35266a`, built **2026-09-04**. That matters: it is
  after `17116a2` (`submit::extended_expiry`), which reached main 2026-08-21
  via #44 — so the expiry sweep IS in the running binary. Checked before
  trusting the result below, because "nothing happened" from a binary that
  lacks the feature proves nothing.
- It PREDATES F-14, so `GET /account/pnl` 404s here. Unrelated to this work;
  k3d is fed by Tilt, the paper host by CI's SHA pipeline.

## What was proven

### 1. An operator extended-hours entry fills, end to end

| | |
|---|---|
| Request | `AAPL.US` buy 1, limit 316.30, tif `day`, `extended_hours: true` |
| core-api | `202` `submitted`, broker id `5882b509-…` |
| Broker | **filled 316.21**, `extended_hours=True`, `type=limit`, `tif=day` |
| Ledger | `GET /positions` → `AAPL.US qty 1 avg_price 316.21` |

The ledger matched the broker to the cent, so the stream ingest closed the loop
as well as the submit path.

### 2. The exit routes as an extended limit

| | |
|---|---|
| Request | `AAPL.US` sell 1, limit 316.00, tif `day`, `extended_hours: true` |
| Broker | **filled 316.12**, `extended_hours=True` |

Round trip: bought 316.21, sold 316.12 — 9c realised loss on one share.

### 3. `expires_at` is 20:00 ET regardless of the phase placed in

Both orders were submitted at 16:13 and 16:14 ET and both came back stamped:

```
expires_at  2026-09-09T00:00:00Z   ==  2026-09-08 20:00 ET
```

A **third** independent measurement of this (two were taken 2026-08-21). An
extended `day` order is not session-bounded, which is the whole reason
`submit::extended_expiry` owns the deadline instead of inheriting one.

Consequence for R2, worth stating because it constrains when that experiment
can run: an order placed AFTER hours dies at 20:00 the same evening, so it can
never rest to the next open. R2's 09:30 experiment therefore requires a
**pre-market** (04:00–09:30 ET) placement, exactly as the spec says.

### 4. The expiry sweep finds an operator's order and declines to cancel it

The sharpest result, and the reason this was worth doing live. A
non-marketable extended limit (`AAPL.US` buy 1 @ 280, submitted 20:14:26 UTC)
was left to age past the 300s `EXTENDED_EXIT_MAX_AGE_SECS` bound:

```
20:19:27  ExpiryStats { expired: 1, ours: 0, canceled: 0, errors: 0 }
20:20:29  ExpiryStats { expired: 1, ours: 0, canceled: 0, errors: 0 }
20:21:30  ExpiryStats { expired: 1, ours: 0, canceled: 0, errors: 0 }
```

First fired at 20:19:27 — **301s** after submission, against a 300s bound. At
451s the order was still `status=new`, `canceled_at=None`.

Both halves in one measurement, and that is the point:

- `expired: 1` — the sweep **saw** it. This rules out the null hypothesis a
  bare "the order survived" would leave open: that the sweep never looked.
- `ours: 0`, `canceled: 0` — the ownership filter classified it as not
  bot-placed and left it alone.

This is the codebase's own rule paying off — a sweep that examines a candidate
and decides to do nothing must not look identical to a sweep with no work
(the ambiguity that hid a real bug on 2026-08-04).

The order was then cancelled deliberately via
`POST /positions/AAPL.US/cancel-orders` → `{"canceled":1,"failed":0}`.

## What this does NOT prove

Stated plainly rather than left for the next reader to discover.

- **The bot exit path.** Everything above is operator-placed. A bot cannot set
  `extended_hours` on the wire (403 for `ROLE_SERVICE`), but core-api DERIVES
  it for service principals in `route_entry_to_extended_session`, converting a
  bot market order into a marketable extended limit — deliberately never for a
  human, whose un-ticked checkbox means what it says. So bot extended orders
  exist, and the `ours: 0` branch above is only the human half of that filter.
  The `ours > 0` branch — the sweep actually cancelling a bot's stale order by
  id — is still unproven live, and needs an activated `sessions: extended`
  spec.
- **The 09:30 boundary (R2).** Still unmeasured, and not measurable in an
  after-hours session for the reason in §3. Needs a pre-market placement.
- **The re-arm after a missed exit.** Slice 1's acceptance ("a bracket is back
  within one sweep interval") was not exercised: these orders carried no
  protective leg.

## Account left as found

```
positions:   1  BTCUSD 0.032951624 long      (the k3d bot's, untouched)
open orders: 1  BTC/USD sell stop_limit new  (its protection, untouched)
```

No AAPL position, no stray orders. Net effect of the session: -$0.09 realised.
