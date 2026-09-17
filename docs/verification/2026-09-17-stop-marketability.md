# A protective stop already through the market closes instead (#165) — verified live on paper 2026-09-17

## What Alpaca actually does with a through stop
Measured first, before designing, on the paper account (ETH/USD, by id, own
orders only):

- Bought 0.005 ETH (filled 2459.10; 0.0049875 after the fee).
- Placed a sell `stop_limit` GTC, stop **2600**, limit 2587, with the bid at
  **~2462**: the exact body `plan::to_alpaca_body` builds for crypto.
- **Accepted** (HTTP 200, `new`). Watched 12:49–12:53 UTC: it stayed `new`,
  `filled_qty 0`, never triggered, while `qty_available` read **0**, so it
  reserved the whole balance. Cancelled by id.

So a through stop is neither rejected nor fired. It is **fake protection**:
the position is unguarded, the balance is locked, and
`plan::protection_state` counts a live reducing stop covering the position as
protected, so no metric ever shows it. A crypto stop only triggers on a price
that CROSSES its level.

**Not measured live: equities.** The coordinator scoped live broker checks to
ETH, since an equity sell stop can open a short. The existing code already
records that equity stops trigger on regular-session prints only
(`submit::http::close_position`), which is what the equity rule below relies on.

## The fix
Both placement paths (the fill trigger and the sweep) go through
`place_and_record`, which now asks `protective_order` for the order to send:

- **Quote.** The fresher of the broker's REST latest quote and the gateway's
  last-value cache (`quote_cache::freshest`): the same pair, and the same
  choice, the order path's risk gate uses. Freshness is
  `SUBMIT_MAX_QUOTE_AGE_NS` (default 30s), read by
  `plan::max_quote_age_ns_from_env` so the two can never disagree about what a
  current market is. core-api makes no new kind of vendor call: it is the
  broker client's existing `latest_quote`, and the cache.
- **`plan::stop_marketability`:**
  - long (a SELL stop, meets the bid): through iff `stop >= bid`;
  - short (a BUY stop, meets the ask): through iff `stop <= ask`;
  - no quote, stale (older than the bound), or unusable (non-positive, crossed,
    future-stamped, unknown side) → `Unchecked`.
- **Not through:** the stop is placed exactly as before.
- **Unchecked:** the stop is placed exactly as before, and counted in
  `protective_stop_marketability_unchecked_total{reason}`. A missing or old
  quote is not evidence either way, so nothing is ever closed on one.
- **Through:** counted in `protective_stop_through_market_total{action}`.
  - **Crypto: `closed`.** A market order for the stop's own quantity, side and
    `client_order_id` (`plan::to_alpaca_close_body`, GTC like the operator
    Close). Sizing is untouched: the same `arm_qty` cap as the stop, so it
    never exceeds the uncovered exposure (#162). Riding the row's protective
    key means the ledger books the fill exactly as the stop's, and the existing
    recorded-order logic retires the row: `RecordedStop::Filled` →
    `SweepVerdict::Retire`. While the close rests it reads `Live`, so nothing
    places a second one.
  - **Equity, regular session (`TradingClient::us_session_phase_or_fixed`):
    `closed`.** A `day` market order with `position_intent`
    `sell_to_close`/`buy_to_close`, so it can never open the other side.
  - **Equity, any other phase: `deferred`.** Nothing is sent and the row stays
    `Failed` (loud, counted in the pending gauge), retried every pass until the
    regular session. A working stop could not have fired out there either, and a
    market close would only queue for the open or be refused.
- **Why closing is not the risky choice here.** The stop's own intent is to
  exit at this level, and the market is already past it. The alternative the
  measurement shows is a resting order that looks like protection and does
  nothing. A spurious close needs the level to sit within the spread of a
  fresh touch, where it is effectively at market anyway; a stale or missing
  quote never closes.
- **Also:** `TradingClient::us_session_phase_or_fixed` now owns the broker
  session with its fixed-window fallback and `session_phase_fallback_total`,
  and the order path's `session_phase_now` uses it.
- **Not changed:** the #161 read epochs and instrument lock (the quote read is
  one more paced call inside the placing row's epoch, only when a placement
  happens), #79 read order, `min(ledger, qty_available)`, crypto GTC, and
  equity `position_intent`.

## Tests
**Unit (`plan.rs`)**
- A long's stop at or above the bid is through; below it is not.
- A short's stop at or below the ask is through; above it is not.
- Stale (bound + 1ns) is unchecked, exactly at the bound is fresh; missing,
  zero, crossed, future-stamped and unknown-side quotes are unchecked.
- Crypto closes in every phase; an equity closes only in `Regular`.
- Close bodies: crypto `market` GTC with no stop/limit/intent on the protective
  key; equity `market` `day` with `sell_to_close` / `buy_to_close`.
- **Property test:** for any side, stop, bid, spread and fresh age, the verdict
  is `Through` exactly when the touch is crossed. So nothing is closed when the
  level is not through, and no through level on a fresh quote is placed.

**Postgres ITs (`protect_sweep_it.rs`)**, against the logging stub broker,
which now also answers latest quotes and `/v3/clock`:

| Test | main logic | branch |
|---|---|---|
| `a_long_s_stop_through_the_bid_closes_the_position_instead` | `stop_limit` placed | `market` sell 0.01 GTC on `capy-1-prot-0`, recorded |
| `a_long_s_stop_below_the_bid_is_placed_as_a_stop` (control) | `stop_limit` | `stop_limit`, one quote read |
| `a_short_s_stop_through_the_ask_closes_with_a_buy` | stop | `market` buy |
| `a_stale_or_missing_quote_places_the_stop_unchecked` (control) | stop | stop |
| `an_equity_through_stop_closes_only_in_the_regular_session` | stop in every phase | `pre`/`post`/`closed`: nothing sent, `failed 1`; `core`: `market` `day` `sell_to_close` |
| `a_superseded_row_at_a_through_newest_level_closes_its_quantity` (#162 level) | stop @ the through level | `market` sell of the superseded quantity |

- **Mutation checks**, each restored afterwards:
  - Through treated as not-through: 4 ITs fail; the stale/missing control
    still passes, as it should.
  - Freshness ignored (`SUBMIT_MAX_QUOTE_AGE_NS` huge): the stale-quote IT
    fails.
- **Every existing sweep IT still passes**, including the #125 exact call-log
  and lock-timing tests: 27 in `protect_sweep_it`.
- **Gates:**
  - `cargo fmt --all --check` and workspace clippy `-D warnings`: clean.
  - `cargo test --workspace`: 96 suites, 2181 passed.
  - Every core-api `#[ignore]` Postgres IT: 25 suites, 136 passed.

## Live paper — PASS, 2026-09-17 13:11–13:17 UTC
**Scope, set by the coordinator.** k3d's armed bots trade BTC, SOXL and SOXS
on this account, so the run used **ETH-USD.X** (no k3d bot trades it) and
touched only its own orders, by id. The account held a pre-existing **SOXL 6**
position (`qty_available` 0) with its stop `a2c38271…` (sell 6 @ 106.61);
both were left untouched and re-read before every order action.

**Rig**
- Local core-api with `RECONCILE_ENABLED=true`, 20s interval, AUTH off,
  `SUBMIT_ENABLED` unset.
- Throwaway `g165-pg` (database `live165`), `g165-rp` Redpanda and
  `g165-redis`, never k3d's. The throwaway ledger held only this run's ETH
  rows, so the sweep and the extended-order expiry could act on nothing else.
- **Quote rig.** Alpaca's REST ETH quote sampled 11–41s old (often past the 30s
  gate), so it alone would read `stale_quote`. Production pairs it with the
  gateway's sub-second last-value cache. A feeder script stood in for the
  gateway: each second it wrote Coinbase's public ETH-USD touch (the venue the
  platform's feed handlers read for this instrument) to `lvc:quote:ETH-USD.X`,
  in the gateway's `QuoteUpdate` shape, stamped with the fetch time.
- **Two binaries**, separate target dirs, told apart by `strings`:
  - `main` @ 6d41f70 has 0 occurrences of `protective_stop_through_market_total`;
  - this branch @ 370217e has 1.

**Before — `main`**
- Ledger row `g165-live-main`: filled 0.005 ETH long, protective level
  **2600**; touch bid 2454.21.
- 13:11:58 `protective stop placed`: `StopLimit` sell **0.0049875 @ 2600**
  (limit 2587), `g165-live-main-prot-0`, broker `307042c5…`.
- Passes at 13:12:20, 13:12:42 and 13:13:05: `ProtectStats { broker_holds: 1 }`.
  **Reported protected.**
- Broker: the stop stayed **`new`**, `filled_qty 0`, from 13:11:58 to 13:13:32,
  with position `qty_available` **0**. Unguarded and locked, and invisible.
- Cleanup: core-api stopped, the stop cancelled by id at 13:13:32, the row
  retired in the throwaway ledger.

**After — this branch, same ETH position**
- Ledger row `g165-live-branch`: filled 0.005 long, level **2600**; touch bid
  2454.72.
- 13:14:07 WARN `protective stop level already through the market: closed the
  protected quantity instead` (sell 0.0049875, stop 2600, broker `120d6875…`).
- Broker: `g165-live-branch-prot-0`, `market` sell GTC 0.0049875, **filled**
  0.0049875 @ 2453.53, 4ms after submission.
- 13:14:29 `protection obligation retired: … broker holds no position`,
  `ProtectStats { retired: 1 }`.
- `/metrics`: `protective_stop_through_market_total{action="closed"} 1`.

**Control — this branch, level NOT through**
- Bought 0.005 ETH (by id); row `g165-live-control`, level **2200**; touch bid
  2453.74.
- 13:15:35 `protective stop placed`: `StopLimit` sell 0.0049875 @ 2200
  (limit 2189), broker `7ab36e5c…`, resting `new`.
- Passes at 13:15:58 and 13:16:20: `broker_holds: 1`. No through or unchecked
  counter fired; `protective_stops_placed_total 1`.
- Cleanup: core-api stopped, the stop cancelled by id at 13:16:47, the ETH sold
  at market (0.0049875 @ 2455.859).

**Final account state (broker read 13:17:05Z)**
- No ETH position, and no `g165-*` order open.
- SOXL exactly as found: 6 shares, `qty_available` 0, stop `a2c38271…` sell
  6 @ 106.61 `new`.
- Containers, feeder and the temporary `main` worktree removed.

## Follow-ups, not in this change
- **Pre-existing through stops.** Any through stop placed BEFORE this lands
  still rests and still reads as protection; this change only stops new ones.
  Worth a one-off check of live stops against a fresh quote on each armed host
  (k3d) before or right after deploy.
- **An equity deferred for hours stays unguarded.** The row is `Failed` and
  counted, but nothing guards the position until the regular session opens.
  That matches what a stop could do out there, and is recorded here rather
  than hidden.
