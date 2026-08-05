# R-BL9 — the post-fill protective stop, verified live (2026-08-04)

> **Superseded in part.** The "crypto still cannot boot" verdict was correct
> when written and is now resolved — see *R-BL10 / R-BL11* at the end. The two
> defects and every measurement below stand as recorded.

**Original verdict: the protective stop works and is proven at the broker. The
crypto bot may not yet boot, because it cannot EXIT a protected position.**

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

---

# R-BL10 / R-BL11 — the exit path, verified live (2026-08-04, later the same day)

**Verdict: the full crypto cycle works end to end. Crypto bots now boot.**

Account flat before and after (0 positions, 0 open orders; equity 32327.78 →
32327.61 across the two runs — spread on ~$13 round trips).

## The fix

Two calls, and their ORDER is forced — opposite for the two protection shapes:

* **`Protection::PostFill` (crypto): cancel, then close.** The resting stop
  reserves the whole position, so closing first finds nothing to sell.
* **`Protection::Attached` (equity): close, then cancel.** The bracket reserves
  nothing and the broker cancels sibling legs itself, so leaving the stop live
  until the position is actually gone means a failed close stays guarded.

A failed *pre*-close cancel skips the close entirely: the balance is still
reserved so the close could not do anything, and stopping there leaves the stop
resting — the position stays protected and the next bar retries.

Cancelling a protective order now also clears `protective_order_id`, putting the
position back in the sweep's view (R-BL11). Without that, `protective_order_id`
was a one-way latch and a cancel-then-failed-close would have left a live
position permanently unguarded with nothing looking for it.

## A third defect, found only by watching the sweep after the cancel

The re-arm worked, and then made things *worse*. Sequence as logged:

```
00:58:09  protective stop placed        id 8538df79…   key …-prot
00:58:20  cancel-orders → canceled 1, "position re-armed for the sweep"
00:58:24  protective stop placed        id 8538df79…   ← THE SAME ORDER
00:58:24  "protective stop already rested at the broker; recording it"
```

`GET /v2/orders/8538df79…` → `status=canceled, canceled_at=00:58:20`.

Alpaca reserves a `client_order_id` against the account's entire order history,
**cancelled orders included**. So the derived key was single-use: the
re-placement was refused as a duplicate, and the recovery path — which existed
to resolve a placed-but-unrecorded order after a crash — resolved the *cancelled*
order and recorded it as live protection. The ledger read "protected" with
nothing resting at the broker: the exact silent-unprotected state the
place-then-record ordering was designed to prevent, reached by another route.

Two fixes, because there were two independent faults:

1. **The lookup now requires a live status** (`is_live_order_status`, an
   allow-list — an unknown status reads as *not* live, because recording
   something that may protect nothing is worse than a duplicate placement
   attempt the key already absorbs).
2. **The key carries an attempt number** (`{entry}-prot-{n}`, migration 0011).
   Concurrent racers within one attempt still collide onto one key and dedup;
   a cancel bumps the counter and frees a fresh one. Without this the lookup
   fix alone would leave a re-armed position permanently un-protectable.

## The proof

Same cycle re-run after the fixes:

```
1. entry 0.0002 BTC with protective_stop_px 60693.01
2. stop #1 placed          f1f8a4e7…   qty 0.0001995   key …-prot-0
3. cancel-orders           canceled 1, re-armed, protective_attempt → 1
4. sweep re-places         7cf7b578…   key …-prot-1   status new   ← A NEW ORDER
   recovery-path uses: 0                                            ← not the dead one
5. cancel + close          canceled 1, position closed
6. final                   0 positions, 0 open orders
```

Step 4 is the one that was broken: previously it recorded the cancelled
`f1f8a4e7…`. It now places a genuinely new, genuinely resting order.

## Method note

The `protective_attempt` mutation initially "passed" — because a `python`
string-replace against the test file had silently not matched after `cargo fmt`
reformatted it, so the assertion was never added. A mutation that produces no
failure is only evidence if you have confirmed the mutation actually applied.
Asserting the pattern was found before writing (`assert ... in s`) is what
caught it.

## Wash trades and the re-place race

Two behaviours worth knowing, neither a defect:

* While a protective stop rests, Alpaca refuses a same-symbol entry as a
  **wash trade** (`opposite side limit order exists`). A strategy that exits
  before re-entering is unaffected, because the exit cancels the stop first.
* Between the exit's cancel and its close there is a window (one HTTP round
  trip, ~100ms) in which the sweep could re-place a stop and make the close
  fail. It self-heals — the next bar cancels the new stop and closes — and the
  window is ~0.7% of a 15s sweep interval. Left as-is deliberately: closing it
  would mean suppressing the safety net during an exit, which is the wrong
  trade.
