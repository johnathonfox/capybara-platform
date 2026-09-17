# A bot does not enter again while its own entry is still working (#154)

## Claim

Verified against main at fcccfcc:

- `services/bot-runtime/src/driver.rs` built `EvalCtx` from broker POSITIONS
  only (`client.get_positions()`); open orders never reached the interpreter.
- `crates/spec-engine/src/interpreter.rs` dropped `position_track` whenever
  the context showed no position for the symbol ("closed elsewhere / stop
  filled"). A submitted-but-unfilled entry looks exactly like that.
- With no track, the entry arm ran again. `RsiThreshold` and
  `ZscoreReversion` are level-triggered, so the flag stays true while the
  condition holds, and every `Enter` became a fresh order.

So an entry that had not filled by the next bar close entered again, on every
bar, up to `max_positions`/gross exposure (which count filled positions only).
The realistic trigger is an out-of-hours entry routed to a resting
extended-session limit. The backtester modelled the same double entry on
untraded bars (PR #141) and pinned it in a test.

## Fix

One fix in the shared interpreter, fed the same fact by both runtimes.

- **spec-engine.** `EvalCtx` gains `working_orders: &[WorkingOrder]`
  (`WorkingOrder { symbol, side: OrderSide }`). `Side::entry_order_side()`
  maps a long's entry to a buy and a short's to a sell. In `on_bar`:
  - no position for the symbol **and** a working order of ours on the entry
    side = **entry in flight**: keep any track, emit nothing for the symbol
    (no entry, and no exit -- nothing has filled), `bars_held` does not advance;
  - no position and nothing working = the old reconciliation (drop the track,
    entry arm free), so a cancelled, expired or rejected entry lets the strategy
    enter again -- it is never stuck;
  - a position (including a partial fill) = unchanged: tracked and
    exit-evaluated; the entry arm cannot run while a track exists;
  - `max_positions` also counts other symbols with an entry in flight and no
    position (their notional is unknown until they fill, so gross exposure
    still counts positions only).
- **core-api.** New `GET /orders/working?strategy_id=<id>`
  (`submit::working`). OPEN comes from the broker (`list_open_orders`, one
  paced read), never `oms_orders` -- that projection is fed by the order
  stream, which is off on a disarmed host, and a stale "still open" would
  leave a strategy unable to re-enter. OWN comes from
  `order_submissions.strategy_id`, keyed by the `client_order_id` core-api
  mints and sends to Alpaca (`submit/http.rs` sets `body.client_order_id`).
  Bracket legs (broker-minted ids), other strategies' and manual orders never
  match. The instrument is the registry id from `order_submissions`, so no
  venue-symbol normalization is involved.
- **bot-runtime.** `CoreApiClient::get_working_orders`; `OrderSink::strategy_id`
  (the id the sink tags orders with is the id the driver looks up, so they
  cannot drift). `on_closed_bar` reads working orders **before** positions --
  the #79 ordering: an entry filling between the reads shows up as a position,
  never as "flat, nothing working". An unreadable read skips the bar, like an
  unreadable position read. Only signal-based engines with an attributed sink
  read it (DCA cadence buys are not gated; an unattributed boot tags nothing it
  could find).
- **backtester.** Intents still queued on an untraded bar are passed as working
  orders (`engine::working_orders`: `Enter` on its entry side, `Buy` as a buy;
  exits trade the reducing side, which the interpreter never reads). On a
  traded bar the queue is resolved before `drive`, so nothing is working.

## What "own working entry" means

An order the broker lists with `status=open` (live per
`alpaca::is_live_order_status`), whose `client_order_id` has an
`order_submissions` row with this bot's `strategy_id`, on the side that OPENS
the spec's direction. A long bot's sells (stops, exits) and a short bot's buys
(covers) are never read as an entry in flight.

## Evidence

- **RED first.** On the pre-fix interpreter, 7 new spec-engine tests failed,
  including the proptest
  `a_slow_fill_never_stacks_a_second_entry` (arbitrary prices, entries resting
  0-3 bars; minimal case "bar 6: entered while an entry was working", seed saved
  in `crates/spec-engine/proptest-regressions/interpreter.txt`).
- **Tests, all green after:**
  - spec-engine: entry still working is not entered again; the broker letting
    it go allows a new entry; a working entry found after a restart suppresses
    entry; an in-flight entry exits nothing and its fill is tracked (stop fires
    after the fill); a partial fill is a tracked position; a reducing-side
    order is not an entry; a short's entry is its sell; another symbol's
    in-flight entry counts toward `max_positions`.
  - bot-runtime driver: `an_entry_resting_at_the_broker_is_not_entered_again_154`
    (1 entry across 3 resting bars, re-entry once the order is gone, lookup by
    the sink's id); working orders read before positions; an unreadable read
    skips the bar; an unattributed sink makes no read. HTTP client: query and
    side parsing, unknown side fails the read.
  - backtester: the #141 test that pinned the double entry is flipped to
    `an_unfilled_entry_is_not_entered_again_on_a_level_signal_154`: one trade of
    1562.5 at 16, final equity 106,250 (the double entry read 112,500).
  - **Determinism, both paths end to end**
    (`bot-runtime/tests/parity.rs::a_slow_fill_decides_the_same_single_entry_live_and_in_backtest_154`):
    the live driver against a broker scripted to rest the entry one bar, and the
    real `backtester::engine::run` over the same bars with that bar untraded.
    Live decides `[(2, enter), (4, exit)]`; the backtest makes one trade entered
    at bar 4 and stopped out at bar 5 -- the same two decisions.
  - core-api: `parse_open_orders` / `own_working_orders` unit tests;
    `tests/working_orders_http_it.rs` against a real Postgres (g154-pg) and a
    stub broker: only this strategy's live order comes back, one broker read
    with `status=open`, a missing `strategy_id` is 400 with no broker read.
- **Mutation checks.**
  - In-flight check removed from the interpreter: 9 tests fail across
    spec-engine, the driver, the backtester and the parity test.
  - `max_positions` counting only positions: the count test fails.
  - Driver passing no working orders to the context: the driver #154 test and
    the parity test fail.
- `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -D
  warnings`, `cargo test --workspace` clean.

## Live paper verification (2026-09-17 03:42-03:46 UTC)

**Rig.**
- Throwaway `g154-pg` Postgres and `g154-rp` Redpanda.
- Branch core-api built locally, bound to 127.0.0.1:56180, with paper keys, `SUBMIT_ENABLED=true`, auth and reconcile off. No k3d, no tilt.
- A logging proxy on :56181 rewrote the bot's market `BTC-USD.X` buy into a GTC limit at 38000, about half the 76,377 bid. It kept `strategy_id`, so each entry was a real, attributed Alpaca order that could not fill.

**Harness (not committed).** The real `driver::on_closed_bar` with the real `HttpCoreApiClient` and `HttpOrderSink { strategy_id: "rsi-154-live" }`:
- a crypto RsiThreshold(2, below 30) spec with `FixedFraction` 0.5%;
- falling bars 76000, 75900, 75800, 75700, 75600, 75500, 3s apart.

Before, the harness was built from `origin/main`'s bot-runtime and spec-engine (15a3219). After, from the branch. Both ran through the same branch core-api, which main's driver never asks for working orders. `strings` confirmed which build was which: `get_working_orders failed; skipping bar` appears 0 times in the main build and once in the branch build.

**Account before:** 0 positions, 0 open orders.

| | main (15a3219) | branch (fix/154) |
|---|---|---|
| Entry orders submitted | 4 (bars 2, 3, 4, 5), qty 0.00211751 to 0.00212592 | 1 (bar 2), qty 0.00211751 |
| Resting buys at the broker after the run | **4** | **1** |
| `GET /orders/working` during the run | not called | bars 0-2: `[]`; bars 3-5: `[{"instrument_id":"BTC-USD.X","side":"buy","client_order_id":"capy-590c550a-…","status":"new"}]` |

On main, each of bars 3, 4 and 5 placed another entry while the first still rested: the defect, live. On the branch, the listing named the resting entry as ours on bars 3-5, and no further entry was sent.

Cleanup:
- All five orders were cancelled by id (each `204`); every one is `canceled` at the broker, and none filled.
- Broker read at 03:46 UTC: **0 positions, 0 open orders**.
- The containers, core-api and proxy were stopped.
