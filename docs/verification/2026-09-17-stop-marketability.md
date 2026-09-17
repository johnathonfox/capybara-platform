# A protective stop already through the market closes -- within a sanity band (#165) — verified live on paper 2026-09-17 (crypto after hours; equity in RTH)

## What Alpaca does with a through stop (measured first)
**Documentation.** Alpaca documents stop triggering only for equities: a sell
stop "will only elect if there is a trade on the consolidated tape at or lower
than your stop price and provided the electing trade is not outside of the
NBBO" (docs.alpaca.markets, *Placing Orders*). Its crypto pages list the
supported order types (market, limit, stop_limit; `gtc`/`ioc`) and say nothing
about what elects a crypto stop. No Alpaca staff statement on it was found
either.

**Probes** (paper, ETH/USD, own orders only, each by id):

| Probe | Order | Market at submission | Result |
|---|---|---|---|
| A | sell `stop_limit` stop 2600, limit 2587 (core-api's own body) | bid ~2462 | accepted, elected, rested `new` unfilled 12:49–12:53 UTC with `qty_available` 0 |
| B | sell `stop_limit` stop 2600, limit **2000** | bid ~2445; tape: **no trades** 13:34:30–13:35:20 | submitted 13:34:51.0786, **filled 13:34:51.0796** @ 2443.70 |
| C | sell `stop_limit` stop 2441.19, limit 2000, **strictly between** bid 2440.864 and ask 2441.52 | same quote before and after | filled immediately @ 2439.78 |

What the probes establish:
- **A crypto stop elects against the QUOTE at submission, not on a trade.** In
  B it filled 1ms after submission with no print on the tape.
- **A sell stop elects on the BID**, including one strictly inside the spread
  (C).
- **Why A is fake protection.** Core-api prices the limit
  `PROTECTIVE_STOP_SLIP_BPS` (50) through the stop. A through stop elects at
  once into a sell LIMIT above the market (2587 against 2462), which rests
  unfilled while reserving the whole balance. Nothing guards the position, and
  `plan::protection_state` counts the live reducing stop as protection.
- **Why not compare against the last trade.** Alpaca's ETH prints were
  110–140s apart and the last one sat above the ask (2448.66 against 2445).
  The check therefore compares against the touch: bid for a long's sell, ask
  for a short's buy.

## The fix
Both placement paths (the fill trigger and the sweep) funnel through
`place_and_record` → `protective_order`.

**1. The market view is read BEFORE the instrument lock** (`MarketView`), once
per sweep group and before the fill trigger's lock.
- **Quote:** the gateway's last-value cache; a cache entry within
  `SUBMIT_MAX_QUOTE_AGE_NS` is used as is. Otherwise the broker's paced REST
  latest quote is read too, and the fresher of the two wins
  (`quote_cache::freshest`, the order path's choice).
- **Session:** for equities, `TradingClient::us_session_phase_or_fixed`
  (broker clock, fixed-window fallback, counted).
- **Why outside the lock:** neither is broker state the lock guards (#79).
  Reading them inside would add up to two paced calls plus the 250ms cache
  timeout to the hold panic waits on (see the lock budget below).
- **Freshness** is judged at DECISION time: `now_ns` is read after the view was
  fetched, against the quote's own timestamp.

**2. `plan::stop_marketability`** judges the stop level:
- **long:** `by = stop − bid`. **short:** `by = ask − stop`. `by < 0` → **not
  through**.
- **band:** `limit = max(spread_mult × (ask − bid), pct% × reference)`, where
  reference = bid (long) or ask (short). `within_band = by ≤ limit`, inclusive.
- **no quote / stale / unusable** (non-positive, crossed, future-stamped,
  unknown side) → **unchecked**.

**3. Action** (`plan::through_action`, explicit arms). Every row below is
counted in `protective_stop_through_market_total{action}`, except
not-through (nothing to count) and unchecked (its own counter):

| Verdict | Crypto | Equity | Counted as |
|---|---|---|---|
| not through | place the stop | place the stop | — |
| through, **beyond the band** | send nothing | send nothing | `refused_far_through` |
| through, within the band | market close | regular session: `day` market close with `sell_to_close`/`buy_to_close`; otherwise send nothing | `closed` / `deferred` |
| unchecked | place the stop | place the stop | `protective_stop_marketability_unchecked_total{reason}` |

- **Refused and deferred rows** are a loud `Failed`: a WARN naming instrument,
  level, bid, ask, distance and band for a refusal, plus `POSITION UNPROTECTED`,
  `protective_stop_failures_total` and the `protective_stops_pending` gauge.
  They stay unrecorded and are retried and re-reported on **every** pass (and,
  being failures, stay first in the #161 rotation). They never go quiet.
- **The close** reuses the row's protective `client_order_id` and the unchanged
  `arm_qty` cap (#162). The ledger books its fill like the stop's, and the
  recorded-order logic retires the row (`RecordedStop::Filled` →
  `SweepVerdict::Retire`). While it rests it reads `Live`, so no second close
  is placed.

**Band defaults and why** (the operator chose "close only within a sanity
band"; all env-configurable decimal strings; an unparseable or negative value
falls back to the default, never to zero):
- `PROTECTIVE_THROUGH_BAND_PCT_CRYPTO` = **2**. A stop more than 2% through
  after at most a sweep interval (60s) means a >2%/min move in BTC/ETH, which
  is rare, or a bad level.
- `PROTECTIVE_THROUGH_BAND_PCT_EQUITY` = **1**. Equities are only ever closed
  in the regular session, where a liquid name moving >1% within a minute is
  rarer still.
- `PROTECTIVE_THROUGH_BAND_SPREAD_MULT` = **3**. On a thin, wide book a few
  spreads is ordinary fill distance, so it widens the band beyond `pct` there
  and never narrows it.
- **Trade-off, stated:** a real crash of more than the band between entry and
  placement leaves the position loudly unprotected rather than closed. That is
  the policy's intent: a typo'd level must not liquidate.

**Lock budget** (`DEFAULT_SWEEP_LOCK_EPOCH_MS`, unchanged at 500ms; analysis
restated in `mod.rs`):
- Worst-case hold: read pair (2 paced calls, 600ms) + budget (500ms) + the one
  acting row's by-id lookup, reclaim cancel, placement and recovery lookup
  (4 calls, 1200ms) ≈ **2300ms + latency**, about 700ms under the 3000ms
  `PANIC_INSTRUMENT_LOCK_WAIT_MS`.
- The #165 quote and clock reads are outside the lock. Inside, they would
  have made it ≈3150ms, past the panic wait.

**Unchanged:** #161 read epochs and lock, #79 read order,
`min(ledger, qty_available)`, crypto GTC, equity `position_intent`.
`TradingClient::us_session_phase_or_fixed` is now also what the order path's
`session_phase_now` uses.

## Tests
**Unit (`plan.rs`, 81 in the module):**
- not through / at the bid / inside the spread;
- a short against the ask;
- band edge for a long (bid 2000 → limit 40: 2040 in, 2040.01 out) and a short
  (ask 2001 → 40.02: 1960.98 in, 1960.97 out);
- a 10× typo, and wide-spread widening;
- stale (bound + 1ns out, bound in), missing and unusable quotes;
- refusal in every asset class and phase; crypto closes in any phase; equity
  only in `Regular` (unknown phase defers);
- env defaults; close body shapes.
- **Property test** `nothing_outside_the_band_is_ever_closed`: for any side,
  stop, bid, spread and fresh age, the verdict matches the formula, and
  `by > limit` never yields `Close` for either asset class or session.

**Postgres ITs (`protect_sweep_it.rs`, 31 total):**

| Test | Result |
|---|---|
| `a_long_s_stop_modestly_through_the_bid_closes_the_position_instead` | market sell GTC on the protective key, recorded |
| `a_long_s_stop_inside_the_spread_is_through_and_closes` | market sell |
| `a_long_closes_at_the_band_edge_and_is_refused_just_past_it` (49980 / 49980.01) | close / nothing sent, `failed 1` |
| `a_short_closes_at_the_band_edge_and_is_refused_just_past_it` (69589.8 / 69589.79) | market buy / nothing sent |
| `a_stop_far_through_the_market_is_refused_and_stays_visible_every_pass` (10×) | 2 passes: no `place:` call, `failed 1` each, unrecorded |
| `a_long_s_stop_below_the_bid_is_placed_as_a_stop` (control) | `stop_limit` |
| `a_stale_or_missing_quote_places_the_stop_unchecked` | `stop_limit` |
| `an_equity_through_stop_closes_only_in_the_regular_session` | `pre`/`post`/`closed` nothing; `core` `day` `sell_to_close` |
| `a_superseded_row_at_a_through_newest_level_closes_its_quantity` | market sell of the superseded qty |
| `a_short_s_stop_through_the_ask_closes_with_a_buy` | market buy |

- The stub's `/v3/clock` answers 404 when no phase is set. A 5xx would cost
  every equity group the client's retry backoff, which stretched the suite
  from 62s to 383s.

**Mutation checks**, each restored afterwards:
- The band always "within": 4 unit tests, including the property test, and the
  3 band ITs (both edges, far-through) fail.
- Through treated as not-through (earlier head): the 4 close ITs fail.
- Freshness ignored: the stale-quote IT fails.

**Gates:**
- `cargo fmt --all --check` and workspace clippy `-D warnings`: clean.
- `cargo test --workspace`: 96 suites, 2186 passed.
- All core-api Postgres ITs: 25 suites, 140 passed.

## Live paper — PASS
**Scope** (coordinator's rules):
- **ETH-USD.X only.** k3d's armed bots trade BTC, SOXL and SOXS on this
  account.
- **Own orders only, by id,** with the account re-read before every order
  action.
- **Pre-existing SOXL left untouched:** 6 shares, `qty_available` 0, stop
  `a2c38271…` sell 6 @ 106.61.

**Rig**
- Local core-api: reconcile on, 20s interval, AUTH off, `SUBMIT_ENABLED` unset.
- Throwaway `g165-pg`, `g165-rp` Redpanda and `g165-redis`; a fresh database
  per run, never k3d's.
- Quote feed: Alpaca's REST ETH quote sampled 11–41s old, so a feeder stood in
  for the gateway. Each second it wrote Coinbase's public ETH-USD touch to
  `lvc:quote:ETH-USD.X` in the gateway's `QuoteUpdate` shape.

### Run 1 — before (main @ 6d41f70) vs the first head (370217e), 13:11–13:17 UTC
- **main**, level 2600, bid 2454:
  - placed `StopLimit` sell 0.0049875 @ 2600 (limit 2587);
  - it stayed `new`, unfilled, for 1m34s with `qty_available` 0;
  - every pass reported `broker_holds: 1`.
- **370217e**, same level: market close on `…-prot-0`, filled @ 2453.53; the
  row retired on the next pass.
- Both heads were told apart by `strings`.

### Run 2 — final head (e446f9c, band), 13:54–13:59 UTC
Binary contains `refused_far_through`. One 0.005 ETH buy (0.0049875 after the
fee) held for scenarios B and A.

**B — far outside the band** (row `g165-band-far`)
- Level **24533.0**: 10× the bid of 2453.3.
- 13:55:46 WARN `protective stop level is FAR through the market: refusing to
  place it or to close the position on it`: stop 24533.0, bid 2454.45, ask
  2454.75, `through_by` 22078.55, `band` 49.0890.
  - Followed by `POSITION UNPROTECTED`.
  - `ProtectStats { failed: 1, placed: 0 }`.
- 13:56:08, the next pass: the same refusal again (bid 2456.18, band 49.1236),
  `failed: 1`.
- `/metrics`: `refused_far_through` 2, `protective_stop_failures_total 2`,
  `protective_stops_pending 1`.
- **Broker:** the only ETH order since 13:55 was the rig's own buy. **Nothing
  was sent.** Position still 0.0049875, `qty_available` 0.0049875: no inert
  stop reserving it.
- The row was then retired in the throwaway ledger to hand the position to A.

**A — inside the band** (row `g165-band-inside`)
- Level **2467.59**: bid 2457.59 + 10, band ≈ 49.
- 13:56:31 WARN `protective stop level already through the market: closed the
  protected quantity instead`, qty 0.0049875, broker `8559cd0c…`.
- **Broker:** `g165-band-inside-prot-0`, `market` sell GTC 0.0049875,
  **filled** @ 2457.60.
- 13:56:53 `protection obligation retired: … broker holds no position`.
- `/metrics`: `closed` 1.

**Control — not through** (row `g165-band-control`)
- New 0.005 ETH buy; level **2200**, bid 2456.7.
- 13:57:37 `protective stop placed`: `StopLimit` sell 0.0049875 @ 2200 (limit
  2189), broker `e2b59235…`, resting `new`.
- 13:57:59 pass: `broker_holds: 1`. `protective_stops_placed_total 1`; the
  through counters did not move.

**Cleanup:** core-api stopped; control stop cancelled by id (13:58:23); ETH
sold at market (0.0049875 @ 2455.76); containers and feeder removed.

**Final account state (broker read 13:58:42Z):**
- No ETH position; none of this run's (`g165-*`) orders open.
- SOXL exactly as found: 6 shares, `qty_available` 0, stop `a2c38271…` sell
  6 @ 106.61 `new`.

## Run 3 — equity, regular session (main @ e60ab37), 16:57–17:00 UTC 2026-09-17
**Rig:** local core-api built from main (binary contains
`refused_far_through`), reconcile on at 20s, AUTH off, `SUBMIT_ENABLED` unset,
throwaway `g165eq-pg` + `g165eq-rp`, no Redis. So the quote came from Alpaca's
REST latest quote, which sampled under 1s old for AAPL in RTH.

**Vehicle:** 1 AAPL bought at market (`capy-9ae719be…`, filled @ 335.84). The
reconcile projected it Filled, then an `order_submissions` row was seeded with
the protective level. k3d was redeployed to e60ab37 minutes earlier and does
not trade AAPL.

**B — far outside the band:** level **3358.50**, 10× the bid of 335.85.
- 16:58:33, 16:58:55 and 16:59:17: WARN `protective stop level is FAR through
  the market`, e.g. bid 335.82, ask 335.86, `through_by` 3022.68, `band`
  3.3582. Each was followed by `POSITION UNPROTECTED`.
- `/metrics`: `refused_far_through` 3, `protective_stop_failures_total 3`,
  `protective_stops_pending 1`.
- **Broker:** no AAPL order besides the rig's buy; position 1,
  `qty_available` 1.

**A — inside the band:** the same row's level moved to **336.97** (bid + 1;
band ≈ 3.36), attempt still 0.
- 16:59:40 WARN `protective stop level already through the market: closed the
  protected quantity instead`, broker `5f792a7a…`.
- **Broker:** `capy-9ae719be…-prot-0`, `market` sell 1, `day`,
  `position_intent` **`sell_to_close`**, submitted 16:59:40.663, **filled**
  16:59:41.384 @ 336.05.
- 17:00:03 `protection obligation retired: … broker holds no position`.

**Final account state (broker read 17:00:19Z):** no AAPL position or open AAPL
orders. SOXL is as found: 6 shares, stop sell 6 @ 106.61 `new`, not through
(bid 115.01).

**Deploy runbook** (below), run against the paper account at the k3d
redeploy: one protective stop (the SOXL one above), not through. No action.

## Owed, not faked
- **Equity out-of-hours defer, live.** The refusal and the RTH close are
  proven live (run 3). The pre/post/closed "send nothing" arm is still proven
  only by the IT against a stub broker.
- **Equity trigger source.** Probes B and C measured crypto only. The equity
  rule relies on Alpaca's documented tape-print election within the NBBO.

## Deploy-time runbook: through stops placed before this deploy
This change only stops NEW through stops. Any placed earlier still rest, elected
into unfillable limits, and still read as protection. At deploy on each armed
host (k3d today; devbox/livebox when armed), before or right after the new
core-api rolls:

1. **List live protective orders.** `GET /v2/orders?status=open&nested=true`
   and keep the `stop` / `stop_limit` orders whose `client_order_id` ends in
   `-prot-<n>`. Include `held` bracket legs via `status=all`, filtered to live
   statuses.
2. **Fresh quote per symbol.** Read `lvc:quote:<instrument_id>` from the
   gateway's Redis, or Alpaca's latest quote if the cache is stale, and note its
   age. Skip anything older than 30s.
3. **Classify each.**
   - Through: a SELL with `stop_price ≥ bid`, or a BUY with `stop_price ≤ ask`.
   - Elected into a dead limit: a SELL with `limit_price > bid`, or a BUY with
     `limit_price < ask`.
4. **For each through stop, decide by hand.**
   - Within the band (≤ max(3 × spread, 2% crypto / 1% equity of the touch)):
     cancel it by id. The next sweep closes the position on a fresh key.
   - Beyond the band: do NOT cancel blindly. Check the row's
     `order_submissions.protective_stop_px` for a bad level first. After a
     cancel the sweep refuses it and reports it every pass.
5. **Record** what was found (count, symbols, action) in the deploy notes.
