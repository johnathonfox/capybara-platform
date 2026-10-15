# `F-26`: a partly filled bracket entry's legs, and what a cancel leaves

**Date:** 2026-10-15, 09:38 ET, regular session.
**Host:** `capybara-paper` (devbox overlay), Alpaca **paper** account.
**Build:** core-api `d2ae466` (measurement).
**Driver:** this session, through the `paper-run` job, scenario `f26`
(`deploy/runners/paper-run/f26.sh`), as the service principal through
core-api's own routes. Run
[38744285239](https://github.com/johnathonfox/capybara-platform/actions/runs/38744285239).
The frames are stored as fixtures
(`services/core-api/tests/fixtures/F26_ORDERS_PROVENANCE.md`).

**Result.** Alpaca cancels a bracket's legs with its parent: 2 ms after it.
Of the three possible outcomes BACKLOG listed, this is (b): the legs are
cancelled and the sweep places its own stop. The filled shares were
unguarded for 27.3 s:
- 2.6 s while the entry was still filling (`F-26` as filed);
- 24.6 s after the cancel, waiting for the next sweep pass, because the fill
  trigger skips every bracket entry.

The fixes close the second gap, and guard the third outcome (c) in case
Alpaca ever leaves a leg behind. The first gap is narrowed and stays open.
Verifying them found two more defects, both fixed here: the order list lags
the trade stream, and a cancel that loses the race to the last fill (`F-37`).
After all three fixes, a part-filled cancel was protected in about 2 s
(run 38757072258).

## What was measured

A bracket BUY LIMIT for 5 AAPL at the bid, 346.34, with take profit 380.97
and stop 311.71. It filled in part on the first attempt (paper fills an
eligible order in part, at random, about 10% of the time).

| UTC | What happened | Source |
|---|---|---|
| 13:38:01.209 | Bracket created; parent and legs share this `created_at` | frames |
| 13:38:09.417 | **Partial fill: 3 of 5** at 346.34. Both legs `held`, qty 5 | `f26-partial` |
| 13:38:10.37 | Protection view: `pending`, covered 0, uncovered 3, "a bracket entry is still filling". It lists the 5-share stop leg, `held` | core-api |
| 13:38:12.028 | **Parent `canceled`** through `POST /positions/AAPL.US/cancel-orders`, which answered `"canceled":1` | frames |
| 13:38:12.030 | **Both legs `canceled`** (take profit .029642, stop .029662) | `f26-all-orders` |
| 13:38:16.57 | Protection view: `arming`, covered 0, uncovered 3, no stops, requested 3 at 311.71 | core-api |
| 13:38:36.676 | **The sweep placed `…-prot-0`**: stop, sell 3 at 311.71, GTC. Logged "protective stop placed" | core-api log, `f26-all-after-sweep` |
| 13:38:57.72 | Protection view: `protected`, covered 3 | core-api |

**Why the cancel touched only the parent.** The symbol-scoped cancel lists
`status=open`, which excludes `held`. So it cancelled the parent alone, just
as bot-runtime's `POST /orders/working/cancel` of an entry does. Alpaca
cancelled the legs itself.

**Teardown.**
- The cancel took the sweep's stop and logged "protective stop cancelled;
  position re-armed for the sweep".
- The close filled.
- The account was left flat. No AAPL order was live afterwards, `held`
  included: `status=all` was read, because `status=open` cannot see a
  `held` leg.

## What it means

**Outcome (b), and the 24.6 s.** Once the parent is dead, nothing rests for
its filled shares. The fill trigger runs the instant the OMS projects the
`canceled` event. But it returned at once for an ATTACHED entry, on the
premise that "an attached bracket is already resting the instant the entry
fills". That premise holds for a fill. It does not hold for a cancel or an
expiry part way. So only the sweep could arm the shares, on its next pass
(core-api's `RECONCILE_INTERVAL_SECS`, 60 s by default and not set on
devbox; the 24.6 s here is where the cancel fell in that cycle).

**Outcome (c) was not seen, but would have been silent.** `plan::coverage`
counted any live leg of a dead parent as active. Two cases would have hit
it:
- **The 2 ms between the parent's cancel and its legs'.** A read in that
  window sees both legs `held` under a `canceled` parent.
- **An expiry, which was not measured.** A day bracket that fills in part
  and reaches the close.

In either, the stop leg read as active: the position read covered, and the
sweep answered `BrokerHolds` while nothing guarded it.

**What is left of the original `F-26`.** Between the partial fill and the
cancel (2.6 s here), the 3 shares had no active stop: the legs wait for the
whole 5. This window stays open, but it is narrower than the backlog row
said:
- **Bot entries in the regular session are market brackets.** bot-runtime
  sends `order_type: market` (`sink.rs`), so a partial completes in
  milliseconds.
- **Out of hours, a bot's limit entry is not a bracket.** It takes the
  post-fill stop shape instead.
- **So a bracket that rests part filled is a limit bracket placed by the
  operator or the service token.** The protection view says so ("still
  filling"). With this fix, cancelling the remainder protects the filled
  shares at once.

**The operator accepted this window as it stands** (2026-10-15: "if it's
still filling it's hard to stop out an order"). BACKLOG `F-26` (resting
half) is ACCEPTED.

## The fix

1. **The fill trigger** (`protect::protect_filled`).
   - `plan::attached_entry_ended_part_filled`: an ATTACHED entry that
     settled with shares filled, but not as `Filled`.
   - For such an entry, the fill trigger now runs the sweep's own pass over
     the instrument (`sweep_now`, through `db::sweep_group`). It does not
     place blind. The pass reads the broker's orders and position under the
     instrument lock, so legs that did survive still count, and nothing is
     doubled. A busy lock or a failed read leaves the row to the periodic
     sweep, as before.
   - A FILLED bracket entry is still left alone, with no broker call.
2. **`plan::coverage`.**
   - A paired group's live legs that are ALL `held` under a cancelled or
     expired parent are dormant, with nothing pending. They were never
     activated, and a dead parent will not fill again.
   - Legs that moved past `held` still guard. Those are the captured active
     shapes: a bracket's take-profit `new` beside its `held` stop, and an
     OTO's stop `new`.
3. **Wording.** The protection view's reason and the sweep's WARN no longer
   say "still filling" for a leg left under a dead parent.

**Tests.**
- **`tests/f26_frames_golden.rs`:** the three captured frames, judged by
  `coverage`:
  - partial: 3 pending, 0 armable;
  - cancelled: everything gone, 3 armable;
  - re-armed: covered.

  A fourth test re-keys the cancelled frame's legs to `held` (status only),
  and finds 3 armable.
- **Unit tests in `plan.rs`:** dead parents `canceled` and `expired`, long and
  short, a bracket and an OTO, the activated-leg controls, and the
  predicate.
- **The coverage proptest:** it now models the held legs of a dead parent.
  `dormant` must include exactly those, and the never-over-arm bound leaves
  them out.
- **`protect_sweep_it`:**
  - `the_fill_trigger_protects_a_bracket_entry_cancelled_part_filled` (arms
    3 at 311.71);
  - `held_legs_under_a_dead_parent_do_not_hold_the_fill_trigger_back`;
  - `a_dead_parent_s_activated_legs_still_hold`;
  - `the_fill_trigger_still_leaves_a_filled_bracket_entry_alone`.

  All 55 pass.
- **Mutations.** Each is caught:
  - skipping the fill trigger's new branch fails three ITs;
  - dropping the dead-parent rule fails two units, the proptest and a
    golden;
  - applying it to activated legs fails a unit and the proptest.

## After the fix: three more runs on `b8fb731`, and a second fix

The deploy of `b8fb731` ended 14:12:05Z.

### Run [38749340707](https://github.com/johnathonfox/capybara-platform/actions/runs/38749340707): the cancel lost a race to the last fill (`F-37`)

This run did not reach the fix. It found a different gap.
- **14:12:58.007:** a bracket buy limit for 5 at 345.27 filled 4. The
  scenario cancelled it, and core-api's cancel answered `"canceled":1`.
- **14:12:58.524:** the last share filled before the cancel landed. The
  entry completed (5 at 345.158), and its take-profit went live (`submitted_at`
  14:12:58.547).
- **14:12:59.664 and .668: Alpaca cancelled both legs**, 1.1 s after the
  fill. core-api sent no cancel for them. The pending cancel of the parent
  evidently met its legs.
- The fill trigger had run at the fill, when the legs were live, so it
  rightly trusted them. Nothing looked again until the periodic sweep
  placed a 5-share stop at 310.74, at 14:13:41.63.
- **5 shares were unguarded for 42.0 s.**

Frames, by the sha256 printed in the log (the log host is not reachable
from this session, so they were not stored):
- `f26-after-cancel` `07bba6c0…`;
- `f26-all-orders` `064a8adc…`;
- `f26-all-after-sweep` `f36cbe59…`.

Filed as BACKLOG `F-37`.

### Run [38749835035](https://github.com/johnathonfox/capybara-platform/actions/runs/38749835035): nothing sent

The bid moved between the scenario's quote and core-api's check. The limit
met the ask, and core-api refused it as marketable (422). Nothing reached
the broker. `f26.sh` now quotes again after that refusal, waits 65 s for the
sweep, and reports a lost race as one.

### Run [38750008791](https://github.com/johnathonfox/capybara-platform/actions/runs/38750008791): the fix fired, and the order list lagged

The first attempt filled in full and was closed. The second:

| UTC | What happened |
|---|---|
| 14:17:29.455 | Bracket buy limit for 5 at 345.09 filled **2** at 345.07 |
| 14:17:31.853 | Parent `canceled`; both legs `canceled` 1.6 ms later |
| 14:17:31.918 | **The fill trigger, 65 ms later:** "a bracket entry ended part filled, so its legs may be gone; sweeping its instrument now" |
| 14:17:32.785 | **Its sweep armed nothing.** It read dormant 5, pending fill 2: "no protective stop placed: the rest is a still-filling bracket entry's" |
| 14:17:50.07 | The periodic sweep placed 2 at 310.58 |

**Why the fill trigger's sweep armed nothing.** A pending fill exists only
under a LIVE parent. So 0.9 s after the trade stream reported the cancel,
the broker's `status=all` order list still showed the entry
`partially_filled`, with its legs `held`. The sweep judges coverage from
that list. The 2 shares were unguarded for 18.2 s: less than before, but
only because the next periodic pass happened to be close.

(The protection view read 3 s after the cancel was the cached one,
`"stale":true`. It is not evidence either way.)

### The second fix: wait for the list to agree with the stream

- Before its sweep, the fill trigger now re-reads the symbol's order list
  every 500 ms (`protect::await_list_catch_up`). It stops once the entry no
  longer reads live (`plan::listed_live`), or after
  `FILL_PROTECTION_LIST_CATCH_UP_MS` (default 5,000 ms).
- If the bound runs out, the trigger sweeps anyway, counts
  `protective_stop_list_lag_unresolved_total`, and the periodic pass checks
  again.
- The wait blocks the OMS consumer, which already waits up to 5 s for the
  instrument lock on this path.

**Tests:**
- A unit for `listed_live`.
- **`protect_sweep_it`:**
  - `the_fill_trigger_waits_for_the_order_list_to_show_the_cancel`: the
    stub lists the entry still filling, and a task flips it to cancelled
    0.9 s later. The trigger arms 3. Without the wait it arms nothing, so
    the test fails.
  - `the_fill_trigger_stops_waiting_for_a_list_that_never_catches_up`:
    bounded at 600 ms, nothing armed.
- All 57 sweep ITs pass.

### After the second fix (`9951d05`, deployed 14:36:16Z): two more lost races

Both runs caught a partial fill, and both cancels lost the race to the
entry's last fill. So neither reached the part-filled path.

| Run | Partial | Entry complete | Legs cancelled by Alpaca | Periodic sweep's stop | Unguarded |
|---|---|---|---|---|---|
| [38752948265](https://github.com/johnathonfox/capybara-platform/actions/runs/38752948265) | 2 of 5, 14:38:20.057 | 14:38:21.293 | 14:38:21.481 / .486 | 14:38:39.88, 5 at 310.20 | 18.4 s |
| [38753556708](https://github.com/johnathonfox/capybara-platform/actions/runs/38753556708) | (attempt 4) | 14:42:51.814 | 14:42:52.935 / .938 | 14:43:51.41, 5 at 310.32 | 58.5 s |

**What the day's five cancelled partials show:**
- The cancel won twice (runs 38744285239 and 38750008791).
- It lost three times (38749340707, and the two above). Each time the
  entry completed, and Alpaca then cancelled its legs 0.19 to 1.1 s later.
- So `F-37` is not a corner case. It is the commoner outcome of the very
  act `F-26` is about.

### The third fix: an ended leg sweeps its instrument (`F-37`)

- **What starts it.** Every OMS transition calls `protect::ensure_protected`.
  A bracket leg has no protection row (the broker mints its id), so the call
  used to stop there. Now, when such an order has ended without filling
  (`plan::ended_unfilled`: cancelled or expired), its instrument is swept at
  once (`protect_after_order_ended`, `db::order_brief`).
- **The same sweep as `F-26`'s.** It waits for the order list to show the
  order ended, then judges with the broker read, so a position still
  guarded reads covered.
- **Spawned, not awaited.** It is only an earlier look than the periodic
  sweep, which stays the backstop. Awaited inline, a burst of cancels (a
  panic flatten) could stall the OMS consumer behind the list wait.

**Tests (`protect_sweep_it`):**
- `a_leg_cancelled_after_its_entry_filled_is_swept_at_once`: the entry
  filled 5/5, its stop leg cancelled, and the list lags 0.6 s; it arms 5 at
  311.71.
- `an_order_ending_beside_a_guarded_position_arms_nothing`: a cancel beside
  a guarded position sweeps but places nothing. A working order, and one
  the OMS has not seen, cost no broker call.

Both fail without the new branch. Letting a working order through fails
the control. All 59 pass.

### After the third fix (`80c33ea`, deployed 15:03:36Z): verified

Run [38757072258](https://github.com/johnathonfox/capybara-platform/actions/runs/38757072258).
This time the cancel won. On the fifth attempt, a bracket buy limit for 5
filled 4, and the scenario cancelled it.

| UTC | core-api |
|---|---|
| 15:06:07.000 | "a bracket entry ended part filled, so its legs may be gone; sweeping its instrument now" (filled 4) |
| 15:06:09.144 | **"protective stop placed": sell 4 at 310.29** (the bracket's level), 2.1 s later, the list catch-up included |
| 15:06:09.759, .766 | Each leg's own `canceled`: "an order ended on an instrument that may want protection; sweeping it now". Those sweeps found the position covered (the next periodic pass counted `broker_holds: 2`) or the lock held, and placed nothing more |

- **The 4 shares were unguarded for about 2 s.** The same case was 24.6 s
  before the fixes, and 18.2 s on the first fix alone.
- **The cancelled no-fill attempts** before it also swept on their legs'
  cancels, and placed nothing (no position).

**Seen in the teardown: an operator-visible change.**
- The scenario's own `POST /positions/AAPL.US/cancel-orders` cancelled the
  protective stop at 15:07:17.93.
- Its leg-ended sweep placed a new one (`…-prot-1`) at 15:07:19.74, 1.8 s
  later. Before `F-37` the periodic sweep re-armed it within 60 s, as that
  route's own doc intends ("forget it, so the sweep re-arms the position it
  guarded"). Now it is within seconds.
- `POST /positions/AAPL.US/close` was unaffected. Under the instrument lock
  it cancelled the new stop ("position is fully reserved by a resting order;
  cancelling it before closing"), and the sweep that cancel started found
  the instrument busy. The close filled.
- **So an operator who cancels a bot position's orders to sell it some other
  way meets the re-armed stop almost at once.** The close route remains the
  way to exit.

Account left flat: 0 positions, 0 open orders, and no AAPL order live
afterwards, `held` included.
