# A superseded fill's quantity gets a protective stop (#162) — tests 2026-09-16, live paper OWED

## The gap
Two entries fill on one instrument and side. The older one (A) never got its
protective stop, e.g. its placement failed. On `main` @ 15a3219:
- `plan::superseded` barred A from arming for as long as a newer filled entry
  (B) existed, and reported it `NotSettled`.
- B arms only `min(B.filled_qty, qty_available)`, its own fill.
- So A's quantity rested with no broker-held stop, indefinitely, and nothing
  counted it: `protective_stops_pending` tracks only `Failed`.

## The fix
- **Superseded rows arm again, for what nothing covers.** A superseded row's own
  stop LEVEL is still stale (#80), so it arms at the NEWEST filled same-side
  entry's `protective_stop_px` (`plan::superseding_row`), not its own.
- **Arm quantity, every sweep placement:**
  `plan::arm_qty = min(filled_qty, |qty_available|, uncovered)`, where
  `plan::uncovered_qty = max(|position| − Σ unfilled qty of live stop-shaped
  orders on the reducing side, 0)`, and 0 when the position is flat or on the
  other side of the entry (#80).
  - `filled_qty`: a row's stop never exceeds its own entry, so each row keeps
    sole ownership of the one stop on its key (`<coid>-prot-<attempt>`), its
    attempt numbering, and the "its stop filled, the trade is over" check.
  - `qty_available`: the broker refuses more (crypto fee shave).
  - `uncovered`: never more stop than exposure. For a SHORT this is the only
    cap: a buy stop reserves no shares, so a short's `qty_available` stays the
    whole position however much is already covered.
- **Newest first.** Within an instrument group the sweep takes rows that are not
  superseded first, then superseded ones, each oldest first. The newest entry
  arms its own fill before anything else. A superseded row then arms only the
  remainder, and one whose trade is really over (#80) finds the position covered
  and arms nothing.
- **Unchanged:** the #161 read epochs and instrument lock (every placement ends
  its epoch, so the next row re-reads before sizing), orders read before the
  position (#79), GTC crypto `stop_limit` / equity `stop` + `position_intent`
  (`to_alpaca_body`), the 404-vs-reserved distinction, and
  `protection_state`'s quantity coverage (#94, now sharing `covered_qty` with
  `uncovered_qty`).
- **Fill trigger unchanged, deliberately.** It places only `PostFill` rows,
  which are crypto: never short, and a resting sell stop reserves the balance,
  so `qty_available` already excludes covered quantity.
- **A gap no row can close is visible.** After a group, on a read the pass has
  not changed since, the sweep warns `POSITION PARTLY UNPROTECTED` and counts
  `protective_stop_uncovered_positions_total{instrument_id}` (and
  `ProtectStats.uncovered_instruments`) when live stops fall short of a position
  a settled row on that instrument opened. Example: a row's own stop was sized
  against a partly reserved balance. It rests, so the row is done, and
  re-sizing it would mean cancelling a live stop.

## Tests (Postgres ITs against a logging stub broker, `protect_sweep_it.rs`)
Before = `main` @ 15a3219 logic, after = this branch.

| Test | Before | After |
|---|---|---|
| `a_superseded_fill_is_protected_at_the_newest_entrys_stop` (A 40000, B 50000; B's stop rests) | no placement | `capy-1-old-prot-0` sell 0.01 @ 50000 |
| `the_newest_fill_arms_first_and_the_superseded_one_covers_the_rest` | B only | B, re-read, then A, both @ B's level |
| `a_gap_no_row_can_close_is_counted` (B's own stop 0.004 of 0.02) | no placement | A arms 0.01; pass 2 `uncovered_instruments 1` |
| `a_short_is_never_protected_past_its_position` (short 2, live buy stops 1.5) | buy **1** placed: 2.5 stop qty on a 2 short | buy 0.5 |
| `a_superseded_short_fill_is_protected` | no placement | buy 1 @ newest 310 |
| `a_superseded_row_whose_trade_is_over_arms_nothing` (#80 control) | pass | pass |

- **Property test** `stops_never_exceed_the_position_and_cover_it_where_rows_can`
  generates 1–5 fills of 1–4 shares, each with no stop, a live own stop, or a
  dead recorded one; long or short; and a position of 1 share up to the rows'
  whole fill. After four passes it asserts:
  - placed quantity ≤ `max(position − pre-existing live stops, 0)`;
  - live stop quantity ≥ `min(99% of position, pre-existing + every stopless
    row's fill)`.
- **Unit tests** (`plan.rs`): `superseding_row` picks the newest filled row, and
  `uncovered_qty` handles partial, dead, wrong-side, short, flat, opposite and
  over-covered cases. `arm_qty` has its own tests.
- **Changed existing test:** `only_rows_a_read_epoch_decided_are_stamped` now
  reads the decided prefix in processing order (newest row first) rather than
  stored order. The property it checks is unchanged.
- **Mutation checks**, each restored afterwards:
  - Uncovered cap removed: the short test and the property test fail.
  - Superseded rows never arm (old rule): 5 fail, including the property test.
  - Stored order instead of newest first: the arm-order test and the stamping
    test fail.

## Live paper — OWED (not run: the account was assigned to another agent)
Recipe, crypto, one instrument:
1. Check the account holds 0 positions and 0 open orders. If it doesn't, stop.
2. Start a throwaway Postgres and Redpanda (`g162-*`) and a local core-api
   (`SUBMIT_ENABLED`, `RECONCILE_ENABLED`, and broker stream on, paper keys)
   with its trading base URL pointed at a fault proxy in front of Alpaca paper.
   The proxy forwards credentials without logging them, logs every call, and
   answers `500` to `POST /v2/orders` whose `client_order_id` equals a
   configurable key.
3. Set the proxy to fail `<A-coid>-prot-0`. As the bot principal, buy A:
   `BTC-USD.X` 0.0004 market, `protective_stop_px` = 40000. The fill trigger and
   every sweep fail A's stop, so the position rests unprotected.
4. Buy B: 0.0004 market, `protective_stop_px` = 45000. The fill trigger places
   B's stop, about 0.000399 after the fee.
5. Clear the proxy fault.
6. **Before (`main` core-api):** over three sweep passes the broker shows
   position ≈ 0.000798 with one live sell `stop_limit` ≈ 0.000399. The log shows
   A never placed, and no `protective_stops_placed_total` increase.
7. **After (this branch, same ledger and position):** the first pass logs
   `arming a superseded entry's uncovered quantity at the newest entry's stop`
   and places `<A-coid>-prot-0` for the remaining ≈ 0.000399 @ 45000. The broker
   then holds two live sell stops whose quantities sum to the position. Later
   passes place nothing, and `protective_stop_uncovered_positions_total` stays
   0.
8. Cleanup: cancel both stops, sell the whole position at market, and confirm
   0 positions and 0 open orders with a broker read.

A short cannot be staged on crypto; the short cap is covered by the ITs only.
