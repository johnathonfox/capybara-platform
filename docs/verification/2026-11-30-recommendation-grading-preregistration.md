# Recommendation grading: pre-registration (DECISIONS 45)

Written 2026-11-30, **before the first recommendation is sent**. The marks
below are proposed for the operator to change; once a recommendation has
been graded they are fixed, and any change to them, to the scores' inputs or
weights, or to `WATCH_DIRECTION_STRONG` / `WATCH_STANCE_PERSIST_TICKS` starts
a new record (noted in the run log below, with the date).

## What is graded

Every recommendation, from either source (`rules` now, `sweep` from W5), at
four horizons, by core-api, on the **index composite**: the index-weighted
mean move of the constituents from their prices when it was sent (SOXX's
holding weights, renormalized over the names priced at both ends, at least
80% of the weight). SOXL's own move is stored beside it for reference and
decides nothing (operator 2026-11-30).

| Horizon | Prices |
|---|---|
| `1h` | Each constituent's last trade at the first watch tick one hour on, if within 10 minutes of it; only for recommendations sent in regular hours whose hour ends before 16:00 ET |
| `close` | The close of the first session at or after it (that day's, if sent before 16:00 ET) |
| `1d` | The close one session after that |
| `5d` | The close five sessions after that |

A **call** is right when the composite rose after "consider an entry", or
did not rise after "stay flat" or "no new entries". "Wait" makes no call; its moves
are recorded.

## Proposed pass marks

The horizon of record is **`1d`**, with `5d` beside it. The baseline is the
composite's own mean one-session return over the sessions the record covers
(every session, recommended or not), so a recommendation is judged against
simply holding the index.

| Recommendation | Passes when, after at least 30 graded calls |
|---|---|
| Consider an entry | Right on at least 55% at `1d`, **and** the composite's mean `1d` return after it beats the baseline by at least 0.20 percentage points |
| Stay flat / no new entries | The composite's mean `1d` return after them is below the baseline by at least 0.20 percentage points (they kept you out of the bad days) |

The 0.20 points on the composite is the 0.50 first proposed on SOXL,
divided by SOXL's 3x leverage and rounded up.

**Stop rule.** At 60 graded "consider" calls, if it is right on fewer than
50% at `1d`, or the composite's mean `1d` return after it is below the baseline, that source's
"consider" recommendations have failed: the page says so beside them, and
whether to keep sending them goes back to the operator. The same at 60
cautious calls whose mean is above the baseline.

Until a source passes, its recommendations are labelled **unvalidated** and
are not a reason to trade. Thirty calls is about a month and a half at one
stance change a day; the record may take longer.

## Not tuned after the fact

No threshold, input or weight is changed because of what the record shows
without starting a new record. A new hypothesis is pre-registered here
first, like D14's.

## Run log

| Date | Event |
|---|---|
| 2026-11-30 | Written; rules source only; `WATCH_DIRECTION_STRONG=40`, `WATCH_STANCE_PERSIST_TICKS=2` |
| 2026-11-30 16:55 UTC | Risk's volatility input also judged against fixed bands of SOXL's ATR as a share of price (LOW < 6%, NORMAL < 10%, ELEVATED < 15%, else EXTREME), the higher of that and the 40-session percentile counting. On the paper host the percentile alone read LOW with SOXL's ATR at 28% of its price after the November crash. One recommendation (`wait`, no call) existed before the change; the record starts from this version |
| 2026-11-30 17:40 UTC | Everything from the constituents (operator): grades are the index composite's move at SOXX's holding weights, SOXL's kept as a reference; the inputs read the composite and index weights; the 0.50-point marks become 0.20 on the composite. No call had been graded (the one `wait` makes none); the record starts from this version |
| 2026-11-30 (W5, before the first sweep) | The `sweep` source is defined as: `services/agent-runner/prompts/watch_sweep.md` as merged with W5, Haiku 5.5 on the cheap tier and Opus 5.5 on the frontier tier, the snapshot core-api freezes (`services/core-api/src/watch/sweep.rs`), a recommendation whenever its action differs from the last finished sweep's. Same marks as `rules`, counted apart. A change to the prompt, the models or the snapshot starts a new `sweep` record, logged here first |
| 2026-11-30 19:55 UTC (W5 fix) | `sweep` source, version 2: SOXL's own row is dropped from the snapshot (the first sweep cited SOXL's 20-session move, against the constituents-only rule), and the prompt says evidence for and against are relative to the chosen action (the first sweep put bullish points under "for" a `no_new_entries`). One sweep (#1, recommendation #3, `no_new_entries`) ran under version 1; it is graded and shows in the page's record, which cannot tell versions apart; when the `sweep` record is judged against the marks, #3 is left out by hand and the count starts from version 2 |
| 2026-12-01 01:20 UTC (flows, before deploy) | `sweep` source, version 3: the snapshot adds `flows` (SOXL's and SOXS's relative volume, and FINRA's off-exchange short-sale share against each fund's own prior average) and lets the funds' volume alerts in; the funds' prices, changes and ATRs stay out. Each sweep row now records its version (`watch_sweeps.version`). Version 2 ran sweeps #2 to the last before this deploy; the `sweep` record is judged from version 3, rows before it left out by version, not by hand. Pass marks unchanged. The `rules` source is unchanged (its scores do not read flows) |
| 2026-12-01 02:10 UTC (stocks' short sales, before deploy) | `sweep` source, version 4: `flows` adds "INDEX STOCKS", the index's stocks' off-exchange short-sale share weighted by the index weights against each name's own prior average, with the heavy names that rose and fell most. Version 3 ran about an hour. The `sweep` record is judged from version 4; pass marks unchanged; the `rules` source unchanged |
| 2026-12-01 06:40 UTC (earnings, before deploy) | `sweep` source, version 5: the snapshot adds `earnings` (the constituents' reports due in the next ten days with their weight, the weight reporting within a week, the last five days' surprises), and the watch's earnings heads-up events reach it with the other events. Version 4 ran about four hours. The `sweep` record is judged from version 5; pass marks unchanged; the `rules` source unchanged |
| 2026-12-01 17:45 UTC (market calendar, before deploy) | `sweep` source, version 6: the snapshot adds `market` (today's session hours or closed, the next session, a half day's early close) from the broker's calendar. Version 5 ran about two hours. The `sweep` record is judged from version 6; pass marks unchanged; the `rules` source unchanged |
| 2026-12-03 02:40 UTC (gap alerts, before deploy) | `sweep` source, version 7. **A correction first:** the market-calendar change above was recorded as version 6 here, but the code's constant stayed 5, so sweep rows labelled 5 and created from 2026-12-01 17:45 UTC to this deploy ran version 6; split version 5's rows at that time, not by the label. Version 7: the watch's gap alerts reach the snapshot's events in a new form: percent from the last regular close (2%, then each further 2%), up and down, checked every 15 minutes in pre-market, at the open, after hours, and overnight from Alpaca's overnight feed (a step must hold two checks); the old once-a-day ATR gap is gone. Earnings-result events (W12, 2026-12-01 21:25 UTC) were also among the events from their deploy and are counted here rather than as a version of their own. The `sweep` record is judged from version 7; pass marks unchanged. **The `rules` source changes too, and two earlier changes to it went unlogged:** its risk score's "Watch events (24h)" input counts every notifying warning and page, so the earnings heads-ups (WARN, from 2026-12-01 06:40 UTC) and the earnings results (WARN, from 2026-12-01 21:25 UTC) have counted toward risk since their deploys; the rows above that call the `rules` source unchanged were wrong on that point. From this deploy the down gaps that count are the new 2% steps (more often, overnight included), and up gaps, which now notify, are left out of the count so the input still means adverse alerts. The `rules` record is not split (nothing has been judged against its marks yet); read the risk scores before and after these three times knowing the input changed |
| 2026-12-03 (W10 earnings risk, written before deploy; the deploy time is the cut) | **`rules` record 2 starts.** The risk score gains one input, "Earnings by next session": the summed index weight of the constituents with a report due today and not yet out (Finnhub has no actual EPS or revenue for it), or due on the next session (the broker's calendar, weekdays if it cannot be read). At least 5% reads normal, 15% elevated, 25% extreme; under 5% low. The risk level stays the highest of its inputs; nothing else in the scores, `WATCH_DIRECTION_STRONG` or `WATCH_STANCE_PERSIST_TICKS` changes. Rules recommendations sent before the deploy are record 1, from it record 2, split by their issue time; the marks and the stop rule are unchanged and counted per record. The `sweep` source moves to version 8, since its snapshot carries the scores and so this input. Operator's choice of rule: "Weight reporting by next session" |
| 2026-12-04 (a tick a minute, written before deploy) | `WATCH_TICK_SECS` 120 → 60 and `WATCH_STANCE_PERSIST_TICKS` 2 → 4: a new stance still holds four minutes before it is a recommendation, and every input is read as before, only twice as often. The `1h` grade's "first watch tick one hour on" lands within a minute of the hour instead of two. Not a new `rules` record and not a new `sweep` version (the sweep runs on its own clock and its snapshot is unchanged); noted so a change in how often the stance flickers can be traced to it |
| 2026-12-06 (sweep version 9, written before deploy) | The board's change reaches the sweep, the brief and the page take as `since_last_close_pct` instead of `day_pct` while the market is closed and today's session has not begun (weekends, holidays, before 04:00 ET): a Sunday sweep read Friday's after-hours -1.95% as the session's drop (about -8%). And a sweep whose action changes on a day with no session (the broker's calendar) is stored and shown but not recommended: the weekend's sweeps sent "stay flat" and "no new entries" by turns every two to three hours. Sweep rows from version 9 are a new version for grading; the `rules` record is untouched |
| 2026-12-22 (Opus 5.6, written before deploy) | `sweep` source, version 10: the frontier tier moves from Opus 5.5 to Opus 5.6 (`claude-opus-5-6`). The prompt, the snapshot and the cheap tier (Haiku 5.5) are unchanged. Opus 5.6 thinks at `medium` effort when none is sent, and none is. The `sweep` record is judged from version 10; pass marks unchanged; the `rules` record is untouched |
