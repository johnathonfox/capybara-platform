# B4-C1 / T-BL2 — a double-close on a short, reproduced and fixed (2026-08-05)

**Verdict: B4-C1 was real. It was reproduced live, flipped a real position
long, and is now fixed at the source.**

Account: Alpaca **paper**, market open. Flat before, flat after (0 positions,
0 open orders; equity 32327.78 → 32327.67 across the runs — spread on 1-share
AAPL round trips).

`T-BL2` had sat open since 2026-07-30 as "B4-C1's actual hazard is still
unproven end to end". It was blocked on market hours, and briefly on a *false*
belief that the account could not short. Both are gone.

## What B4-C1 claimed

`close::closeable_side_qty` sized a short cover from the **ledger**, unclamped
by `qty_available`. The ledger does not move until the cover *fills*, so two
covers inside that window each buy the whole short and the position ends up
long by the same size with no protective legs. The risk engine cannot catch it:
its only net-position rule blocks a *sell* below zero, not a *buy* above.

The code said so explicitly, and justified it:

> *"Unclamped by `qty_available` (that's a sell/fee-shave concept); a buy is
> never shortability-gated. Buying power is the broker's concern."*

That reasoning is correct about shortability and fee-shave, and irrelevant to
the actual mechanism.

## The reproduction

The first attempt fired two closes **concurrently** and did NOT reproduce it —
Alpaca rejected the second itself:

```
403 40310000 insufficient qty available for order (requested: 1, available: 0)
   existing_qty: 1   held_for_orders: 1   related_orders: [<close #1>]
```

That is a genuine broker-side backstop, and it is likely why this survived so
long unseen: the *obvious* way to test it is blocked. The real path needs close
#1 to have **filled**, so there is no resting order reserving anything and no
position left to protect.

The second attempt targeted that window:

```
short opened      broker=-1    ledger=-1
close #1 filled   broker=FLAT  ledger=-1     <- the window
close #2 fired    accepted by core-api AND by Alpaca
RESULT            broker=+1    ledger=-1     <- FLIPPED LONG
```

Neither guard fired. The risk engine passed a *buy*. Alpaca had no position
left to reserve, so the second cover was simply an opening long. The account
was flattened immediately.

## The fix

The short branch now clamps to broker truth, exactly as the long branch always
has:

```rust
let qty = ledger_qty.abs().min(qty_available.abs());
if qty > Decimal::ZERO { Some(("buy", qty)) } else { None }
```

Measured first, not assumed: `qty_available` **mirrors the position's sign** —
a short of 1 reports `qty: -1, qty_available: -1` — so the clamp compares
magnitudes. A 404 (no position at all) reads as zero, which is precisely the
state that must produce no order.

This is the third instance in two days of one underlying rule: **size from
broker truth, never from our own ledger.** LESSONS has carried it for the close
path since the legacy system; the protective stop needed it on 2026-08-04
(fee-shaved crypto buys), and the short cover needed it here.

## The proof

Same window, same commands, fixed binary:

```
start             broker=-1    ledger=-1
close #1 filled   broker=FLAT  ledger=-1     <- the same window
close #2 fired    {"error":"nothing closeable"}
RESULT            broker=FLAT  ledger=-1     <- no long opened
```

## Blast radius before the fix

Any second close on a short issued between fill and ledger catch-up — a UI
retry, a double-click, an operator refresh, an admin flatten racing a manual
close. The reconcile interval bounds the window: 10s in this rig,
`RECONCILE_INTERVAL_SECS` in a deployment.

The close key (`B4-BL1`–`B4-BL4`, fixed 2026-08-02) narrowed the doorway by
making a retry replay the *same* `client_order_id` so the dedup fires. It did
not close the hazard: any path producing a *different* key — a server-minted
one, a second tab, a different actor — reached it. That key is still the right
idea, but as defence in depth, not as the fix.

## What did NOT catch this

- 380 green unit tests. One of them,
  `short_ledger_covers_with_buy_of_abs_ledger_unclamped_by_available`,
  **asserted the bug as intended behaviour** — it demanded a cover of 3 against
  a broker holding 0. A test can encode a defect as a requirement and still
  look like coverage.
- The risk engine, by design (`risk/validate.rs` guards sells below zero).
- Alpaca, in the only window that matters.
- The concurrent double-close — which the broker blocks, and which is the test
  most people would write first.

## Tests added

`a_short_cover_is_clamped_to_what_the_broker_still_holds` pins the three cases
(full short held, broker released, partial release).
`a_short_cover_can_never_flip_the_position_long` asserts the invariant across
ledger/broker pairs: a cover never exceeds the broker's own position, so it can
never cross zero.

## Reproducing

`docker run` Postgres (`:55432`) + Redpanda (`:19092`), topics
`broker.order_updates.v1` + `oms.order_events.v1`, core-api with
`AUTH_ENABLED=false`, `SUBMIT_ENABLED=true`, `RECONCILE_ENABLED=true`,
`RECONCILE_INTERVAL_SECS=10`. Market must be **open** and the symbol
`shortable: true` (`AAPL`, `SPY` — `SOXL` and all crypto are not).

Open a short, fire close #1, poll broker+ledger every 0.25s, and fire close #2
the instant `broker == FLAT && ledger == -1`.
