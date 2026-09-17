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

## Review follow-ups

An independent review of the first cut blocked on four gaps. Each is fixed below. Tests were written first where the old code could fail them. Every fix was mutation-checked: I reverted the fix and confirmed the named tests fail.

1. **HIGH: a failed working-orders read delayed exits.**
   - **Before:** the driver skipped the whole bar before reading positions.
   - **Now:** the driver still reads positions and passes `working_orders: None`, meaning unknown, to the interpreter. A symbol with a position is decided exactly as before, exits included. A symbol without one enters nothing on the guess, and its track is kept.
   - **Tests:**
     - `driver::an_unreadable_working_order_read_still_exits_a_held_position`
     - `driver::an_unreadable_working_order_read_enters_nothing`
     - `interpreter::unknown_working_orders_never_delay_an_exit_and_never_enter`
   - **Mutations:** restoring the early return fails both driver tests. Treating unknown as "none working" fails the interpreter and driver tests.

2. **HIGH: a GTC entry that never fills froze its symbol.**
   - **Now:** the shared interpreter counts consecutive bars its entry rests. At `spec_engine::MAX_ENTRY_REST_BARS` (5 bars of the spec's timeframe) it emits `Intent::CancelEntry { symbol, side }`. It emits it again on each later bar the entry still works, so a cancel that did not take is retried.
     - **Live:** the driver resolves the ids from the same bar's read, keeping only our entry-side orders on that symbol. `HttpOrderSink` cancels each one by id through the new `POST /orders/working/cancel`.
     - **Backtester:** `queue_decisions` withdraws the queued entry at once, as a broker cancel takes effect before the next bar.
   - **Why the cancel endpoint is safe:** core-api refuses (404) any id that `order_submissions` does not attribute to the calling strategy, before any broker call. It never cancels symbol-wide.
   - **Why N is a constant, not config:** it is a fixed interpreter value, like `REALIZED_VOL_LOOKBACK_BARS`.
     - An env knob could make bot-runtime and the backtester or promotion gate decide differently, which breaks principle 8.
     - The published spec schema must not be changed in place, so a spec field would mean a new spec version.
   - **Cancel when the signal stops holding: not done.** Edge-triggered signals like `SmaCross` are false on the very next bar by construction, so every slow entry of theirs would be cancelled after one bar. It is deterministic, but wrong for half the signals.
   - **Tests:**
     - `interpreter::a_stale_resting_entry_is_cancelled_after_the_bound_and_the_symbol_frees`
     - `driver::a_stale_entry_is_cancelled_by_its_own_ids_only`
     - `sink::a_cancel_entry_cancels_each_own_order_by_id`
     - `backtester::a_stale_queued_entry_is_abandoned_after_the_bound_154`
     - parity `a_stale_gtc_entry_is_abandoned_the_same_way_live_and_in_backtest_154`: live decides enter (bar 2), cancel (bar 7), enter (bar 9); the backtest never fills the abandoned entry and fills the fresh one at bar 10.
   - **Mutations:** never emitting the cancel fails 5 tests. A backtester that does not withdraw the entry fails its test and the parity test.

3. **MEDIUM-HIGH: pacer load.**
   - **Now:** `submit::open_orders_cache::OpenOrdersCache` holds one account-wide open-orders list, shared by every caller and filtered per strategy afterwards.
     - It is single-flight: concurrent callers wait for one read.
     - TTL comes from `WORKING_ORDERS_CACHE_TTL_MS`, default 1500; 0 disables it.
   - **It must never hide an entry its caller just placed:**
     - Every placement through `submit_order` invalidates the list, success or error, since an error can follow an accepted order. So does every own-order cancel.
     - A read that was in flight when an invalidation happened is returned to its waiters but never stored.
     - A bot reads again only on its next bar, after its own placement returned.
     - The remaining gap is a different symbol of the same bot deciding in the same instant. The interpreter covers it by counting an entry it decided but has not seen filled toward `max_positions`: `interpreter::an_entry_just_decided_elsewhere_holds_a_slot_before_any_read_lists_it`.
   - **Tests:**
     - 5 cache unit tests: shared read, single-flight, invalidate, overtaken read not stored, TTL 0 and failed reads.
     - IT `callers_share_one_broker_read_until_an_order_changes`: 6 callers make 1 broker read, and a cancel forces a fresh one.
     - IT `submit_http_it::a_placement_invalidates_the_cached_open_orders`, for both an accepted and a failed placement.
   - **Mutations:** removing either invalidation fails its IT.

4. **MEDIUM-HIGH: fill/position race.**
   - **Now:** one bar of grace. After an own entry was decided or last seen working, the first bar that shows neither it nor a position enters nothing and keeps the track. A position showing up ends the grace at once.
   - **Why this and not something else:**
     - A terminal non-fill status (cancelled, expired, rejected) is not visible in the open-orders read.
     - Reading it would mean a per-order broker lookup on exactly the bars the pacer can least spare.
     - The cost of the grace is bounded: a cancelled or rejected entry waits one bar before re-entering. What it prevents is a doubled position.
     - It is modelled identically in both paths, because it lives in the interpreter.
   - **Tests:**
     - `interpreter::a_fill_the_positions_read_has_not_caught_up_with_is_not_entered_again`
     - `interpreter::an_entry_the_broker_let_go_can_be_entered_again_after_one_bar_of_grace`
     - The proptest `a_slow_fill_never_stacks_a_second_entry` now also lags the position read by 0-1 bars after a fill and rests entries up to 7 bars. It asserts: no entry while working, filled-but-invisible, or held; cancels only while working; never more than `MAX_ENTRY_REST_BARS` bars working.
   - **Mutation:** removing the grace fails 7 tests.

5. **Nit:** `working.rs` now documents that `held` never reaches the parser (`status=open` excludes it), and why that read must not become `status=all`.

## Second review follow-ups

Branch rebased onto main dff3df5, which includes #163.

1. **HIGH: the stale-entry bound did not survive a restart.**
   - **Before:** `entry_rest_bars` was a counter in memory.
   - **Now:** each `WorkingOrder` carries `submitted_ns`, and the rest is `spec_engine::bars_rested(bar_ts, width, submitted_ns)`: bars CLOSED since submission, `round((bar.ts_ns + width - submitted_ns) / width)`.
   - **Where `submitted_ns` comes from:**
     - Live: the broker's `submitted_at` (else `created_at`) through `GET /orders/working`. An own order with neither readable fails the read, so a dropped entry can never read as "nothing working".
     - Backtest: `StrategyEngine::submission_ns(bar)`, the deciding bar's close, stamped on the queued intent.
   - **Why round rather than floor:** live submissions land seconds after the close, and anything under half a bar counts as the same bar.
   - **Gaps in the bar stream:** elapsed bar widths are counted, so a weekend on `1d` counts toward the bound, identically in both paths.
   - **Tests:**
     - `interpreter::a_restart_mid_rest_still_abandons_the_entry_at_the_right_bar`: a fresh interpreter mid-rest cancels at the entry's 5th bar, day 7, not day 11.
     - `driver::a_restarted_bot_still_abandons_a_stale_entry_on_time`.
     - `interpreter::bars_rested_counts_closed_bars_since_submission`: exact, latency, before-submission, no-width and saturating cases.
     - `working::submission_time_falls_back_to_created_at` and `working::an_own_order_without_a_readable_time_fails_the_read`.
   - **Parity:** both parity tests are unchanged in outcome. The RSI parity spec is now `1h` to match its hourly bars.
   - **Mutation:** going back to an in-memory counter fails both restart tests.

2. **MEDIUM: the open-orders cache is per replica.**
   - `WORKING_ORDERS_CACHE_TTL_MS` above `MAX_WORKING_ORDERS_CACHE_TTL_MS` (10s) is now a startup configuration error, through `submit::config::working_orders_cache_ttl`.
   - The module doc now states that the no-double-entry property depends on that margin below the shortest (1m) timeframe, not on invalidation, which does not cross replicas.
   - **Tests:** `a_ttl_within_the_margin_is_accepted` and `a_ttl_approaching_a_bar_is_refused`.
   - **Mutation:** disabling the check fails the refusal test.

3. **LOW: invalidation on every mutation.**
   - Invalidation moved onto `TradingClient` itself. The cache is keyed on its `mutation_generation()`, which `place_order`, `cancel_order_by_id` and `cancel_all_orders` bump once the call returns, success or error.
   - Every path through the one shared client now invalidates without a per-caller hook: order submission, the own-order cancel, symbol-scoped cancel for Close and panic, cancel-all, and the protection sweep's placements. There is no edit in `protect/mod.rs`, so nothing conflicts with #163.
   - **Tests:**
     - `alpaca::every_open_order_mutation_bumps_the_generation_and_reads_do_not`, using the sweep's own `to_alpaca_body` order, a failed placement, a failed single cancel, and cancel-all.
     - The placement and cancel integration tests.
   - **Mutation:** removing the bump from `place_order` or `cancel_order_by_id` fails the unit test and the matching integration test.

**Gates:**
- `cargo fmt --check`, workspace clippy `-D warnings` and `cargo test --workspace` are clean.
- Every core-api Postgres-gated integration test passed on a throwaway Postgres.

No paper account was used for these fixes.

## Live paper re-verification of the review fixes (2026-09-17 04:11-04:14 UTC)

Branch head ba449fe, same rig and proxy as the first run below. The harness was extended to 12 falling bars, 3-4s apart. The account held 0 positions and 0 open orders before the run.

What the logging proxy and the broker recorded, bar by bar:

| Bar | `/orders/working` | Decision | At the broker |
|---|---|---|---|
| 0-1 | `[]` | none | |
| 2 | `[]` | Enter | core-api **422 `stale_quote`**: rejected, never sent |
| 3 | `[]` | grace | |
| 4 | `[]` | Enter | limit 38000, `capy-ab3a30a2…`, `new` |
| 5-9 | lists `capy-ab3a30a2…` | none (bars 5-8); **CancelEntry** on bar 9, its 5th resting bar | bot's own `POST /orders/working/cancel` → 200, order `canceled` |
| 10 | `[]` | grace | |
| 11 | `[]` | Enter | limit 38000, `capy-068a1a84…`, `new` |

- **Proven live:**
  - A stale entry is abandoned by the bot itself after `MAX_ENTRY_REST_BARS`, cancelled by id through the attribution-checked endpoint.
  - The grace bar follows both a rejected entry (bar 3) and a cancelled one (bar 10), then a fresh entry is allowed.
  - Never more than one entry of ours was working at the broker.
- **Not reached:** the working-orders cache served no hit here, because reads were more than 1.5s apart. Its sharing and invalidation are proven by the integration tests above.
- **Cleanup:**
  - The last resting order (`47fea0a5…`) was cancelled by id (204).
  - Both broker orders ended `canceled`; neither filled.
  - Broker read at 04:13:51 UTC: **0 positions, 0 open orders**.
  - The containers, core-api and proxy are stopped.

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
