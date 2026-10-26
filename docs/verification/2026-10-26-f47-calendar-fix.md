# F-47 and the daily-scan pause on the paper host, 2026-10-26: the calendar comes back whole, and day 1 ran without it

**What deployed:** #302 merged at 13:51Z (09:51 ET) and deployed at 14:01Z
as `d5a3667`. It carries:
- the earnings-calendar split (BACKLOG F-47; S1 record
  `docs/verification/2026-10-25-etf-calendar-probe.md`);
- the daily-scan pause (DECISIONS 26).

The F-44 D live gate's first scan ran at 08:30 ET (12:30Z), before the
deploy.

**Runs (all read-only):**
- paper-run `scan-pause-readback` and `etf-calendar-probe`, run 40335980190,
  14:02:52Z to 14:03:18Z;
- paper-run `f47-day1`, run 40336504147, 14:06:18Z to 14:06:31Z;
- devbox-diagnostics with `service=idea-scout`, run 40335987803 (idea-scout's
  log).

**Read-only:**
- `GET`s to core-api as the service principal, and Finnhub's calendar only.
- No setting was written: a write during the gate would put a paused interval
  over today's scan ideas.
- No order was sent.

## The calendar after the split

| Window | Whole | First half | Second half | Lost to the halves |
|---|---|---|---|---|
| 10-26 to 11-24 (S1's window) | **4,212** | 2,685 | 1,527 | 0 |
| 10-05 to 10-23 | 660 | 125 | 535 | 0 |
| 10-23 to 11-09 (`f47-day1`) | 2,714 | 967 | 1,747 | 0 |

- **Yesterday the same 30-day window answered 1,500 rows.** It now answers
  4,212, and the halves add up to it with nothing lost.
- **Today's context window (10-26 to 11-09) holds 2,685 rows.** Before the fix
  one request returned at most 1,500, so this morning's scan and contexts read
  a calendar missing at least 44% of that window.
- **SOXX holdings missing from both of S1's capped answers are now listed:**

  | Report date | Holdings |
  |---|---|
  | 10-27 | NXPI, TER |
  | 10-28 | KLAC |
  | 10-29 | INTC, ENTG, MPWR |
  | 11-02 | ON, TSEM |

  These are the earliest dates in the window, the ones a full page dropped.
  The other holdings S1 found keep their dates (AMD 11-03, QCOM 11-04 and so
  on).
- **Correction to S1:** TSEM (Israel) is in the calendar (11-02). S1 counted
  it among the unlisted foreign holdings because its only date fell in
  S1's lost early dates.
  - The foreign listings not in the calendar are six: TSM, SKHY, ASML, ASX,
    UMC and STM. That is 9.29% of SOXX's weight (3.25 + 2.62 + 1.50 + 0.90 +
    0.61 + 0.41), not 10.33%.
  - ARM and TSEM are listed.
- **Not listed in 10-26 to 11-24:** AVGO, CRDO, LRCX, MRVL, MU and TXN.
  LRCX and TXN reported 10-21. The others presumably report after 11-24;
  that was not checked.

## The pause, deployed

- **The service principal reads the setting:** `GET
  /settings/idea_daily_scan` returned 200,
  `{"key":"idea_daily_scan","value":"on","default":"on","source":"default","set_by":null,"set_at":null,"changed":null}`.
- **Its history is refused to the service principal:** `GET
  /settings/idea_daily_scan/history` returned 403 `forbidden`.
- **idea-scout's first ticks after the deploy (14:00:34Z):**
  - `daily scan setting value=on`;
  - then `today's scan already ran before this restart; not repeating it`.

  So the new gate's already-ran branch works live: a deploy after the scan
  does not scan again.
- **Not run:** pausing, an Analyze while paused, and Resume. Only an admin
  can change the setting (`require_admin`), and the harness holds only the
  service token. That check is the operator's, on `/ideas`. With all of
  today's scan ideas already judged, a pause today voids no gate day under
  the runbook's rule.

## Day 1 of the F-44 D live gate ran on the capped calendar

The 08:30 ET scan (12:30:21Z, session 10-23, universe 12,557, ranked 7)
posted 5 ideas. The committee judged all five by 12:35:38Z:
- every one passed core-api's gate;
- every one carries the gate flag `EarningsUnknown`;
- every one has a 10-day horizon;
- none has been submitted.

| Idea | Setup | Committee | Next earnings, fixed calendar | What it should have been |
|---|---|---|---|---|
| AMT | `base_break`, long | OVERWEIGHT | **10-27, before open** | **Dropped by the scan**: 2 trading days after the scan's session (10-23), inside `IDEA_EARNINGS_BLACKOUT_DAYS` (2) |
| HWM | `base_breakdown`, short | UNDERWEIGHT | **10-29, before open** | Kept (4 trading days after the session), but flagged `EarningsWithinHorizon` (3 trading days from 10-26), not `EarningsUnknown` |
| CBRE | `base_breakdown`, short | UNDERWEIGHT | not listed (10-23 to 11-09) | Unchanged: `EarningsUnknown` |
| PHM | `base_break`, long | OVERWEIGHT | not listed | Unchanged |
| VG | `base_break`, long | OVERWEIGHT | not listed | Unchanged |

**For the live record:**
- Day 1's candidate set is not the one the swing funnel produces with a whole
  calendar: AMT would not have been posted.
- HWM's committee run read "earnings unknown" for a report inside its hold.
- Whether day 1 counts toward the five, or is void with the window moved one
  day later, is the operator's decision. The runbook's void rule covers
  pauses, not a defective input.

## What is still open

- **The pause's own check on the paper host** (an admin: Pause, Analyze while
  paused, Resume). It is safe today: all of today's scan ideas are judged, so
  no gate day is voided.
- **The day-1 decision** for the F-44 D live record (above).
