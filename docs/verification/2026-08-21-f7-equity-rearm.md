# F-7 — the sweep re-arms an equity that lost its bracket legs

**PASS, live paper, 2026-08-21 ~12:50 ET.** The half of `F-7` that unit tests
and the crypto path could not reach.

## Why a manual bracket, not the bot

`soxl-long-only` v58 is an SMA(10/30) cross on 15m regular-session bars. A
cross is a transition, not a state. Reconstructed from `md_bars_1m`, fast sat
BELOW slow on every 15m bar of 2026-08-21 (−0.11 at the open widening to −1.49
by 12:30), so no entry could fire. The last golden cross was 2026-08-20 12:15
ET; the last death cross 13:15 ET the same day.

The reconstruction is trustworthy because it reproduces the bot exactly: the
computed crosses in buckets 10:45 and 11:45 ET imply orders at 11:01 and 12:01
ET, and the two real entries on 08-20 were submitted at 15:01:01Z and
16:01:02Z. Match to the second.

**Waiting on a signal was the wrong plan.** A manual bracket produces a
byte-identical submission row — `order_class: bracket`, `stop_loss` present —
so `derive_protection` records the same level and shape. The test is therefore
runnable on demand in any session, in about two minutes.

## A defect found DURING the test, in the fix itself

Placing the bracket immediately exposed a bug that 533 green tests missed.
Alpaca holds a bracket's stop leg at `status=held` while the take-profit rests
at `new`, and `?status=open` EXCLUDES `held`:

```
LEG limit sell limit=128.42 status=new    <- returned by ?status=open
LEG stop  sell stop=114.15  status=held   <- NOT returned
```

`protection_state` therefore saw one `limit` order and called a fully guarded
position Unprotected. It did not stack a second stop only because the bracket
reserves the balance, so `qty_available` was 0 and `protective_qty` zeroed the
order downstream — luck, not design. It would also have left every
bracket-guarded equity at `not_settled: 1` forever, which is the permanent-noise
state `F-7` was half about, reintroduced in a new shape.

`is_live_order_status` already allow-lists `held`. **The predicate was never
wrong; the query starved it.** Fixed in `4c360a5` with a separate
`live_orders_query` (`status=all`, filtered client-side), deliberately NOT by
widening `open_orders_query` — that one backs the symbol-scoped CANCEL, where a
wider set changes what gets cancelled.

The unit test that missed this handed `protection_state` a
`{"status":"new","type":"stop"}` object directly. The vendor never produces
that shape for a bracket. **The test was right about the predicate and silent
about the pipe feeding it.**

## The run

| Step | Evidence |
|---|---|
| Manual bracket | SOXL 2 @ 118.96, `capy-a80c3c55…` |
| Intent recorded | `protective_stop_px=114.15`, `protection_shape=attached` — the first equity entry ever to record either |
| Guarded, pre-injection | `ProtectStats { wanted:1, placed:0, broker_holds:1 }` |
| Fault injection | both legs cancelled (204, 204) → position `qty=2 avail=2`, genuinely naked |
| **Re-armed in ~40s** | `type=stop side=sell qty=2 stop=114.15 tif=gtc`, `capy-a80c3c55-…-prot-0`, broker `37798edc` |
| Platform side | `"protective stop placed"`, `ProtectStats { placed:1 }`, `protective_order_id` recorded |

A plain `stop`, NOT `stop_limit` — the crypto-only concession correctly did not
leak onto the equity path.

Position closed afterwards through the one order path. **Account left flat: 0
positions, 0 open orders.**

## Known cosmetic issue, not fixed

The `"protective stop placed"` log line prints `limit_price: 113.57925` while
the order actually sent carries no limit. `plan()` still computes the field and
`to_alpaca_body` correctly omits it for equities, but the log implies something
that was not sent.
