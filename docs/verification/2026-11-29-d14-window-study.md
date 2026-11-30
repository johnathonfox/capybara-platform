# D14 window study: do the core measures say anything about the desk's window? (pre-registered 2026-11-29)

**Status: pre-registered, not yet run.** Everything under "Pre-registration"
was written and committed before any of the study's intraday data was pulled.
Results are appended below it and must not change it. A change to a rule after
this commit makes the run exploratory, and the record says so.

- Plan: `PLAN.md` D14. Decisions: DECISIONS 36 (evidence first), 41 (judged
  on the underlying stocks), 42 (24-hour monitoring).
- The operator chose these marks on 2026-11-29: the moderate set (t ≥ 1.5).

## Pre-registration

### Universe and weights

- **Constituents:** the 30 equities in iShares' SOXX holdings file of
  2026-10-22 (`crates/context-sources/tests/fixtures/ishares/soxx_holdings_2026-10-24.csv`),
  at those weights, the stand-in for ICESEMIT's weights (DECISIONS 41). SOXX's
  own price is not used.
- **Survivorship:** today's weights applied to every past day. A name with no
  bar on a day is left out of that day and the remaining weights are
  renormalized; every result states its average coverage.
- **SOXL** and **QQQ** are pulled beside them. SOXL is reported, never gated
  on (DECISIONS 41). QQQ is the relative-strength benchmark.

### Data

- Alpaca market data, feed `sip`, adjustment `all`, read on the paper host by
  paper-run scenarios (`d14-bars-1`, `d14-bars-2`, one per date range; first
  written as one scenario, `d14-bars`, split after its first run timed out). Daily bars, and 30-minute bars filtered
  down to the slots below; nothing else is kept.
- **Period:** 2021-08-25 (SOXL's index switch) to 2026-05-28.
- **Held back:** 2026-05-29 to 2026-11-27, the walk-forward's held-back six
  months (DECISIONS 36). Not read by this study.

### The window and its return

- **Window:** 10:00 to 15:30 ET (7:00am to 12:30pm PT), the desk's trading
  window. Start price: the open of the 30-minute bar beginning 10:00 ET. End
  price: the close of the bar beginning 15:00 ET.
- **Composite window return** for a day: the weight-averaged window return of
  the constituents with both bars that day.
- Days with an early close are dropped (the window does not exist).

### The five measures and their go rules

Each is read at the window's start, from **completed daily bars only**
(through the previous session), on a composite price index: the constituents'
weighted daily close-to-close returns chained from 100. "Go" means the measure
would allow an entry.

| # | Measure (DECISIONS 34, 41) | Go when |
| --- | --- | --- |
| 1 | Trend | Composite close above its 20-day EMA, and that EMA higher than 5 sessions earlier |
| 2 | Trend strength | ADX(14) on the composite above 20 and +DI above −DI |
| 3 | Participation | Index-weighted share of constituents closing above their own 20-day SMA above 60% |
| 4 | Relative strength | Composite ÷ QQQ, its 10-session change above zero |
| 5 | Volatility | Composite ATR(14) as a % of price below its trailing 252-session median |

The composite has no intraday high and low of its own; for ADX and ATR its
daily high and low are the weighted averages of the constituents' high and
low returns against the previous close.

### What passes

A measure **passes** when all of these hold on the study period:

1. Go-day minus no-go-day mean composite window return has a Welch t-stat of
   at least **1.5**.
2. That difference has the same sign in the first and second halves of the
   period (split at the median date).
3. At least **100** go days.
4. The go-day mean composite window return exceeds **0.10%** (a round-trip
   cost).
5. **Basket check:** among constituents with at least 100 go days, those
   whose own go minus no-go difference has the composite's sign carry at
   least 60% of the index weight.

### What stops the build

The build stops, and the design goes back to the operator, if **no measure
passes**, or if the **best** measure (highest t) shows a positive go minus
no-go difference in only one calendar year.

### Reported, not gated

- SOXL's window return on each measure's go and no-go days, after a 0.10%
  round trip, and how closely SOXL tracked 3 × the composite in the window.
- The overnight split (DECISIONS 42): each close-to-open move of the
  composite and of SOXL, split into after hours (16:00 close to the last
  after-hours bar), the dark stretch (that bar to the first pre-market bar),
  and pre-market (that bar to the 9:30 open). The share of the worst 5% of
  moves that landed in the dark stretch. Extended-hours volume beside it.
- 1-minute against 5-minute decision bars is **not** tested here: 30-minute
  data cannot show it. It moves to the walk-forward (D11).
- Every run of this study is logged at the end of this file with its commit,
  so the number of tries is known.

## Results

Not run yet.

## Run log

Every attempt, so the number of tries is known. A data pull that fails before
its data is complete is not a run of the study: no analysis read it.

| # | When (UTC) | Commit | What happened |
| --- | --- | --- | --- |
| 1 | 2026-11-30 00:12 | `cede35d` | Refused by the harness before anything ran: the commit had no scenario file (a branch mistake) |
| 2 | 2026-11-30 00:12–00:33 | `ff615f9` | Data pull only. Daily bars complete (5 pages, 43,017 rows); 30-minute page 1,389 timed out after 60 s, so the pull failed with nothing printed. Alpaca returned far fewer bars per page than estimated (about 1,400 pages, not 120). Fixed: up to four tries per page, and the pull split into two date ranges |
| 3 | 2026-11-30 00:36–00:46 | `4a30b24` | `d14-bars-1`: complete (765 pages, 126,888 rows; every symbol but SKHY), but the data block printed empty: 60,000-character lines exceed the container log's 16 KB line limit. Re-wrapped at 4,000 characters |
