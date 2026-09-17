# A superseded fill's quantity gets a protective stop (#162) — verified live on paper 2026-09-17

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

## Live paper — PASS, 2026-09-17 04:22–04:28 UTC
**Rig**
- Alpaca PAPER behind a logging proxy that forwards credentials and never logs
  them.
- A local core-api with reconcile on, AUTH off, and a 25s sweep interval.
- A throwaway `g162-pg` Postgres and `g162-rp` Redpanda (never k3d's).
- Two binaries, built into separate target dirs and checked apart by `strings`:
  - `main` @ 15a3219, which has 0 occurrences of
    `protective_stop_uncovered_positions_total`;
  - this branch @ d4c321f, which has 2.
- One ledger was shared across both phases, so the branch started from exactly
  the state main left.

**Starting state**
- Broker read at 04:22:19Z: 0 positions and 0 open orders.
- Two real market buys of `BTC/USD` 0.0004, at 76184.685 and 76154.6, left a
  position of **0.000798** after fees, with no stop.
- Ledger: `live162-a` (older, stop 40000) and `live162-b` (newer, stop 45000),
  both filled 0.0004, neither with a protective order.
- **Deviation from the planned recipe:** the "A's stop failed" state was
  seeded directly (A with no protective order) rather than produced through a
  fault proxy. The sweep decision under test is the same: A has no stop, and B
  is newer and filled.

**Before — `main`, 4 passes (04:24:21–04:25:44Z)**
- Pass 1 placed only `live162-b-prot-0`: sell `stop_limit` **0.0004** @ 45000.
- Every pass logged `not arming: a newer filled entry on this instrument
  carries the current stop` for `live162-a`.
- Passes 2–4 reported `ProtectStats { placed: 0, not_settled: 1,
  broker_holds: 1 }`, and `protective_stops_pending` stayed **0**. The gap was
  invisible.
- The broker afterwards showed position **0.000798** (`qty_available`
  0.000398) with one live stop of **0.0004**, leaving **0.000398 BTC
  unprotected**.

**After — this branch, 4 passes (04:26:17–04:27:40Z), same ledger and broker
state**
- Pass 1, on one read (orders, then position), logged `arming a superseded
  entry's uncovered quantity at the newest entry's stop`
  (`own_stop_px 40000, newest_stop_px 45000, qty 0.000398`). It placed
  `live162-a-prot-0`: sell `stop_limit` **0.000398** @ 45000 (limit 44775,
  GTC), recorded against `live162-a` on attempt 0.
- Passes 2–4 reported `ProtectStats { placed: 0, broker_holds: 2,
  uncovered_instruments: 0 }`, with one read pair each
  (`protective_stop_sweep_broker_reads_total 4`) and no further placement.
- The broker afterwards (04:27:55Z) showed position **0.000798** with live
  stops **0.0004 + 0.000398 = 0.000798**. The whole position is covered and
  total stop quantity equals the position; it does not exceed it.

**Cleanup**
- Cancelled only this run's two stops, by id (`b62b8c88…` and `fe516a78…`),
  both `canceled`.
- A market sell of 0.000798 filled at 76115.3.
- **Final broker read at 04:28:16Z: 0 positions, 0 open orders.**
- Containers removed.

A short cannot be staged on crypto; the short cap is covered by the ITs only.
