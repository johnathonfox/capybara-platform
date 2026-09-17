# #168 — the bot exit's unlocked gap, reproduced live and closed

**2026-09-17, 19:33–19:40 UTC.** Alpaca **paper** account. Local rig, not k3d:
plain `docker run` Postgres + Redis + Redpanda and `cargo run -p core-api`
armed against paper (`SUBMIT_ENABLED=true`, `RECONCILE_ENABLED=true`,
`AUTH_ENABLED=false`), `SUBMIT_MAX_QUOTE_AGE_NS` widened because no feed
handler runs in this rig. Credentials came from `.env` and were never printed.
The binary under test is the one this branch builds, so there is no image-pin
question to get wrong.

**Instrument: `ETH-USD.X`, deliberately.** k3d is running and armed against the
**same** paper account, with four live bots — `btc-1h-mean-reversion`,
`btc-1h-zscore-mean-reversion-tight`, `soxl-long-only`,
`soxs-intraday-mean-reversion`. A bot exit issues a *symbol-scoped* cancel, so
testing on BTC would have let a k3d bot cancel this run's protective stop (and
vice versa). No bot trades ETH.

## 1. The defect, reproduced live

Preconditions matched the 2026-09-16 incident exactly: a crypto position whose
resting protective `stop_limit` reserves the whole balance.

```
ETH/USD  sell stop_limit  0.005985  new   capy-5fa4149e-…-prot-0
position ETHUSD  qty 0.005985  avail 0
```

Then the **old** exit's first call, on its own — `POST /positions/ETH-USD.X/cancel-orders`
— followed by the gap before the close:

| UTC | what happened |
|---|---|
| 19:39:10 | `/cancel-orders` → `{"canceled":1,"failed":0}` |
| 19:39:11.204 | `protective stop cancelled; position re-armed for the sweep` (`rearmed: 1`) |
| **19:39:14.470** | **the sweep placed a new stop** — `broker_order_id 194e171f-…`, `ProtectStats { wanted: 1, placed: 1, … }` |
| 19:39:25 | ledger row now reads `194e171f-…`, `protective_attempt` **1** (was `e4c4bba0-…`, attempt 0) |

At that moment the broker held `capy-5fa4149e-…-prot-1` and `qty_available` was
back to **0**. The close that the old exit would have sent next was therefore
aimed at a position the sweep had just re-reserved — and the reverse ordering,
with the close's sell landing first, is the `403 40310000` that produced the
false `POSITION UNPROTECTED` on 2026-09-16.

The sweep interval was set to `RECONCILE_INTERVAL_SECS=5` to make the window
land deterministically rather than waiting on the 30s default. The window
itself is not created by that setting — the production default only makes it
rarer, which is why this went six weeks without being seen.

## 2. The fix, from the same state

One request, `{"cancel_resting": true}` — exactly the body `bot-runtime` now
sends:

| UTC | what happened |
|---|---|
| 19:39:54.610 | `POST /positions/ETH-USD.X/close` with `cancel_resting` |
| 19:39:55.310 | `protective stop cancelled; position re-armed for the sweep` (`rearmed: 1`) |
| 19:39:55.310 | **`pre-close cancel done under the instrument lock`** (`canceled: 1`) — same millisecond, same request |
| 19:39:59.414 | sweep runs (4s later, inside the old vulnerable window) and finds the position gone: `protection obligation retired` |
| 19:39:59.417 | `ProtectStats { wanted: 1, placed: 0, not_settled: 0, failed: 0, blocked: 0, broker_holds: 0, retired: 1, uncovered_instruments: 0 }` |
| 19:40:06 | ETH flat at the broker |

Same instrument, same 5s sweep interval, same starting state. Under the old
sequence a sweep landed 3.3s into the gap and **placed**; under the new one a
sweep landed 4.1s after the close and **retired**. That is the difference the
lock makes, and it is the whole fix.

**No `POSITION UNPROTECTED` was logged at any point in either run** — `grep -c`
returns 0 across both logs, and `failed` stayed 0 in every `ProtectStats`.

## 3. What this run does NOT prove

- **`bot-runtime` itself was not run.** The change there is that its crypto
  `Exit` sends one request instead of two, covered by
  `sink.rs`'s `a_crypto_exit_is_one_locked_call_that_cancels_first` and
  `a_refused_crypto_exit_makes_exactly_one_call_and_does_not_improvise`. The
  request body driven above is byte-identical to the one it now sends.
- **The `Blocked` outcome was not observed live.** It needs the broker to
  refuse a placement for insufficient balance, which is a race this fix exists
  to prevent — so it is covered by fault injection instead, in
  `protect_sweep_it.rs`'s `a_balance_committed_elsewhere_is_blocked_not_a_failure`,
  with `a_refusal_with_the_balance_still_free_is_a_failure` as the control that
  stops the change from swallowing genuine failures. Both were mutation-checked:
  disabling the classification turns the first back into `failed: 1, blocked: 0`,
  which is the 2026-09-16 behaviour.

## Account

**This run's footprint is flat: 0 ETH positions, 0 ETH orders.** Every order it
placed was closed or cancelled.

**The account as a whole is not flat**, and deliberately so. It holds
`SOXL 6` (`qty_available 0`) with a resting `capy-bd0b0ddc-…-prot-0` sell stop.
Both pre-date this run, belong to the k3d `soxl-long-only` bot, and were never
touched.
