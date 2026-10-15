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

The fix closes the second gap, and guards the third outcome (c) in case
Alpaca ever leaves a leg behind. The first gap is narrowed and stays open.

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

## After the fix

To be added: the same scenario on the deployed fix. Expected: the stop is
placed within about a second of the cancel, so the protection view read 3 s
after it says `protected`. core-api should log "a bracket entry ended part
filled, so its legs may be gone; sweeping its instrument now".
