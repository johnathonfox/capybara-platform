# R-BL9 — the post-fill protective stop, verified live (2026-08-04)

**Verdict: the protective stop works and is proven at the broker. The crypto
bot still may not boot, because it cannot yet EXIT a protected position.**

Account: Alpaca **paper**. Flat before (0 positions, 0 open orders, equity
32327.91) and flat after (0 positions, 0 open orders, equity 32327.78 — the
−0.13 is spread on a ~$13 round trip).

## What was proven

A crypto entry carrying an intended stop level produced a real broker-held
`stop_limit`, resting at Alpaca:

```
symbol           BTC/USD
type             stop_limit
side             sell
qty              0.0001995
stop_price       61169.47
limit_price      60863.62265      (50 bps through the stop)
time_in_force    gtc
status           new
client_order_id  capy-eee50105-…-prot     <- derived from the entry's key
id               dc83533f-b141-4ae7-93d6-d06f6a049228
```

and the same broker id was recorded in `order_submissions.protective_order_id`,
which is what retires the row from the sweep.

Both callers were exercised. The **sweep** placed this one — the entry had
already filled while the first defect was being fixed, which made it a genuine
backstop test rather than a staged one. The **fill trigger** shares the same
`protect_one`, so the placement half is proven for both; the trigger's own
dispatch is covered by unit and DB tests.

## Two defects the live run found, and neither test suite could

Both were invisible to 377 green unit tests, a green workspace, clean clippy,
and DB tests passing against a real Postgres. Both needed a real broker.

**1. Sizing from the ledger instead of the broker.** The entry filled `0.0002`
BTC, but Alpaca fee-shaves a crypto buy, leaving `0.0001995` available. A stop
for the full `0.0002` was rejected outright:

```
403 40310000 insufficient balance for BTC (requested: 0.0002, available: 0.0001995)
```

Fixed by sizing to `min(filled_qty, |broker qty_available|)`
(`plan::protective_qty`). LESSONS has carried this exact rule for the close path
since the legacy system; the protective stop is a close in waiting and obeys it
identically. Having the rule written down was not enough — it had to be applied.

The system behaved correctly around the defect: it failed loudly, left the row
flagged, and the sweep retried. Nothing was silently unprotected.

**2. The position lookup used the wrong symbol, and failed silently.** Orders
take the slashed `BTC/USD`; the positions endpoint answers to the slashless
`BTCUSD`. `position_qty_available` maps a 404 to zero, so the wrong symbol read
as *"no position to protect"* — and the sweep went **completely quiet over a
live, unprotected position**, indistinguishable from having no work to do.

Fixed by using the existing `position_lookup_symbol` helper, which already
encoded this rule for the close path. Two further changes make the failure mode
non-silent next time: the zero-available branch now logs and meters, and the
sweep logs whenever it *examined* candidates, not only when it acted.

This is the more dangerous of the two. The first defect was loud; this one made
an unprotected position look like a quiet, healthy system.

## What is NOT proven, and why crypto still cannot boot

A resting crypto stop reserves the **entire** position. Measured directly:

| state | `qty` | `qty_available` |
|---|---|---|
| after fill, no stop | 0.0001995 | 0.0001995 |
| protective stop resting | 0.0001995 | **0** |
| after cancelling the stop | 0.0001995 | 0.0001995 |

Three consequences, all measured, none hypothesised:

1. **The exit path cannot close.** `close_position` sells
   `min(ledger, qty_available)` = 0. The sink closes *then* cancels, which is
   the wrong order here — the cancel that would release the balance happens
   after the close that needed it. It self-heals on the *next* bar, which on a
   1h timeframe means up to an hour holding a position the strategy wanted out
   of.
2. **Re-entry is refused as a wash trade** while the stop rests:
   `403 40310000 potential wash trade detected … opposite side limit order exists`.
3. **No OCO for crypto**, which is why the take-profit leg is deliberately
   dropped rather than placed alongside the stop.

The table's third row is also the fix: cancelling first restores the balance, so
the exit must **cancel the protective order before closing** for
post-fill-protected instruments.

Until that lands, `spec_boot::assert_live_safe` still refuses a crypto
`signal_based` spec — with an updated reason naming the exit path rather than
the now-solved protection problem. A bot that can open a crypto position it
cannot promptly close is worse than one that does not trade crypto at all.

## Residual: the sweep does not re-arm after a cancel

Once `protective_order_id` is recorded, the row leaves the sweep's view. If that
order is later cancelled — which the exit path does deliberately — nothing
re-places a stop. Harmless today, because the cancel only happens as part of
closing; it becomes load-bearing the moment the exit path starts cancelling
first. Either clear `protective_order_id` on cancel, or have the sweep confirm
the recorded order is still open.

## Reproducing

Plain `docker run` Postgres (`:55433`) + Redpanda (`:19092`), topics
`broker.order_updates.v1` and `oms.order_events.v1`, then core-api with
`AUTH_ENABLED=false`, `SUBMIT_ENABLED=true`, `RECONCILE_ENABLED=true`,
`RECONCILE_INTERVAL_SECS=15`, `SUBMIT_MAX_QUOTE_AGE_NS=600000000000`. No
k3d/Tilt. Reconcile synthesises the fill onto `broker.order_updates.v1`, so the
OMS projects it and the trigger fires without a live `trade_updates` stream.

Then `POST /orders` with the body bot-runtime now builds for crypto: a simple
market order, `time_in_force: gtc`, `protective_stop_px` set, no `order_class`.
