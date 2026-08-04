# R-BL8 — a bot-EMITTED order, end to end, with broker-held protection

**Date:** 2026-08-04
**Branch:** `r-bl8-notional-precision`
**Account:** Alpaca **paper**. Left flat — 0 positions, 0 open orders, confirmed
at the broker.

Rig: throwaway Redpanda + `postgres:16`, `cargo run -p core-api`, and
`bot-runtime` in registry mode. Bars published straight onto `md.bars.1m.v1` by
a scratchpad harness (`tools/synth` publishes TRADES, which the consolidator
aggregates on real wall-clock minutes — far too slow to drive a strategy to an
entry inside a verification run).

---

## What R-BL8 was, and what it found

R-BL8 said: no bot-EMITTED order had ever been proven end to end, because the
local rig had no bar source. Closing it found **the bot order path had never
worked at all**.

Three real rejections, in sequence, each uncovering the next:

1. `notional value must be limited to 2 decimal places` — `Enter`'s notional is
   `equity * target_fraction`, and a real equity is not a round number.
2. `crypto orders not allowed for advanced order_class: otoco`
3. `fractional orders must be simple orders`

None of this was reachable by any test, because no bot order had ever left the
process.

## The capability matrix, measured

Probed directly against paper, not read from documentation:

| asset class | attached bracket | standalone `stop` | standalone `stop_limit` |
|---|---|---|---|
| crypto | refused (`not allowed for advanced order_class`) | refused (`invalid order type for crypto order`) | **accepted** |
| equity, fractional | refused (`fractional orders must be simple`) | accepted | accepted |
| equity, whole share | **accepted** | accepted | accepted |

A notional order is fractional by definition. So the shape bot-runtime sent —
notional + bracket — is refused for **every** asset class. Whole-share `qty` +
attached bracket is the one combination that carries both protective legs.

Two further facts the probe established, both initially misread:

- The crypto `limit` refusal (`insufficient balance ... available: 0`) was **not**
  a capability limit — the `stop_limit` had already reserved the whole position.
  With no OCO for crypto, a stop and a take-profit cannot coexist on one
  quantity.
- The window between a crypto fill and a post-fill stop is **not** milliseconds.
  bot-runtime acts on bar closes and has no fill notification, so the stop would
  land up to a full bar later — an hour on `btc-reversion-v1`'s 1h timeframe.

## The proof

`r9-equity`, an AAPL `signal_based` spec, registered → approved → activated by a
real admin session, with bot-runtime booted in registry mode. Bars published to
trigger an SMA(2/3) upward cross.

Recorded in `order_submissions`:

```
 client_order_id                           | strategy_id | strategy_version | status    | broker_order_id
 capy-a8a8b20b-1914-43d5-a9be-5001d18e8a0e | r9-equity   |                1 | submitted | 1bcb5a9f-...
```

The same order at Alpaca, `?nested=true`:

```
parent: AAPL buy qty 1 | type market | class bracket | status accepted
   leg: sell qty 1 type limit  limit 343.2  status held     <- take-profit, 312 * 1.10
   leg: sell qty 1 type stop   stop  296.4  status held     <- stop-loss,   312 * 0.95
```

**Both protective legs are held at the broker**, atomic with the entry — no
window in which the position exists unguarded. The entry is a whole share, and
it carries `strategy_version`, so R-BL5's versioned attribution rides the whole
way through a genuinely bot-originated order.

The full chain ran: published bar → `driver::on_closed_bar` → `spec_engine`
intent → `sink` → core-api's one order path → Alpaca.

## What changed

- Entries size in **whole shares**, floored (`equity * target_fraction / mark`).
  Floored rather than rounded: `max_gross_exposure` is a cap, so overshooting
  is the one direction that is never safe. A fraction worth less than one share
  floors to zero and is skipped **loudly** — an entry the spec asked for
  silently not happening is the backtest/live divergence principle #8 exists to
  prevent.
- DCA's `Buy` keeps notional sizing (a simple order, no bracket — the documented
  pre-existing exception), with notionals truncated to 2 decimals.
- **Crypto `signal_based` specs are refused at boot**, with a reason naming why.

## NOT proven

- **Crypto bot trading**, deliberately: it is refused at boot. Re-enabling it is
  `R-BL9` — a fill-triggered `stop_limit` placed from core-api, where the fill
  event already arrives (`oms/consume.rs`), plus an unprotected-position sweep
  built on the machinery `admin/panic_report.rs` already has.
- **A bot-emitted handover.** The bot reported its running version correctly in
  an earlier run of this rig, but a version flip while holding a real
  bot-opened position was not staged.
- **The fill itself.** The order was `accepted` with both legs `held`; it was
  cancelled and the account flattened rather than left to fill.
- **Sizing arithmetic.** `qty 1` is a valid whole share and the mechanism is
  proven, but the exact `equity * target_fraction` the account produced was not
  independently recomputed.
