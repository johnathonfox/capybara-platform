# `F-11` follow-on — a malformed `client_order_id` is refused before the gap check

**Date:** 2026-09-15, 16:29–16:31 ET (20:29–20:31 UTC), after the close.
**Account:** Alpaca **paper** `PA34F0YHZ7B7`, equity $32,119.56.
**Build:** commit `420f0bf` on `fix/f11-gap-check-after-id-validation`, deployed
to the armed k3d stack as
`capybara_core-api:f11-order-1789504038@sha256:59f0ea2994ff564e411ea41130d9084d5973a98f668fa1202c9313a85fb511a8`,
pinned by digest. The script refused to run until the **Running** pod's
`imageID` matched that digest, so a cached layer could not stand in for the fix.

## The defect

Found live on 2026-09-11 (`docs/verification/2026-09-04-f11-overnight-gap.md`,
follow-up section, on PR #71's branch): `place` ran the overnight gap check
before validating `client_order_id`. An operator order with a malformed key
logged `operator order exceeds the overnight gap budget; allowed` and was then
refused `bad_client_order_id`. The warning — and the `overnight_gap_unknown`
counter, on the same path — counted orders that never went anywhere, and the
check spent a broker account read and two queries on a request that was already
dead.

## The fix

Validation moved above the gap check. Nothing else in `place` changed.

`tests/submit_http_it.rs` drives the real handler against a stub broker that
counts `GET /v2/account` — the only account read on that path, so a hit means the
gap check ran. On the old order it failed (`left: 1, right: 0`); on the new one
it passes. A `None` marketdata pool short-circuits the check before the broker
and would pass either ordering, which is why the test supplies one.

## Live, through core-api's own `POST /orders`

The same over-budget order each time — `SOXL.US` buy 250 @ limit 60, `day`;
worst case `250 × 60 × 13.51%` = **2026.61** against 5% of equity = **1605.98** —
varying only the principal and the key. An operator session came from
`POST /auth/login`; the bot used `BOT_SERVICE_TOKEN`. `allowed_warns` counts
core-api log lines matching the WARN, from one second before each request.

| Case | Principal | `client_order_id` | Result | `allowed` WARNs |
|---|---|---|---|---|
| A | operator | `not-a-uuid` | **422** `bad_client_order_id` | **0** |
| B | operator | fresh `capy-<uuid>` | **202** `submitted`, broker `71f41a00-14f4-41e0-a511-bf4cafa6ae99` | **1** |
| C | bot | fresh `capy-<uuid>` | **422** `overnight_gap_exceeds_daily_kill … 2026.607… against … 1605.9780` | 0 |
| D | bot | `not-a-uuid` | **422** `bad_client_order_id` | 0 |

- **A is the fix.** On 2026-09-11 the identical request logged one WARN; here it
  logs none.
- **B and C are the regressions that keep the gap check honest:** an
  over-budget operator order is still warned and placed, and a bot's is still
  refused with the figures. Without them, A's zero would be equally consistent
  with the check having stopped running.
- **D is the one behaviour change**, recorded in the commit: a bot order that
  is BOTH malformed and over budget is now refused for the key rather than the
  gap. Both are 422.

Only B produced an `order_submissions` row. C and D were refused before
submission.

## Cleanup and account state

Cancelled through the platform, `POST /positions/SOXL.US/cancel-orders` →
`{"canceled":1,"failed":0}`. Broker truth for B afterwards: `status=canceled`,
`filled_qty=0`. `SOXL` positions `[]`, open `SOXL` orders `0` — and the script
refused to start unless both were already empty, so the SOXL-wide cancel could
only have touched B.

**The account is not flat, and that is not this verification's doing:** it
holds `BTCUSD 0.040632165` long with its resting protective `stop_limit`
(`capy-7e083677-…-prot-0`), both the running k3d BTC bot's and untouched. All 16
k3d pods were Running after the core-api roll.
