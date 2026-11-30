# D14 window study: do the core measures say anything about the desk's window? (pre-registered 2026-11-29)

**Status: run once, 2026-11-30. Verdict: STOP.** No measure passed, so under
the pre-registered stop rule the build goes back to the operator. The
pre-registration below is unchanged since `fdaa119`.

Everything under "Pre-registration" was written and committed before any of
the study's intraday data was pulled. Results are appended below it and do not
change it.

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

Data: `d14-bars-1` and `d14-bars-2` (run log 4 and 5), concatenated into
220,459 rows (sha256 of the parts `4158d6f7…5449` and `3ad0d843…ffac9`, as the
scenarios printed them). Analysis: `2026-11-29-d14-window-study/analyze.py` at
the commit that adds this section, run once. The rows are kept beside it as `d14_rows.csv.gz` (3 MB), so `python3 analyze.py <(gunzip -c d14_rows.csv.gz)` reprints every figure. SKHY has no bars on Alpaca; its
weight was spread over the rest, as pre-registered.

Study days: 1184 (2021-08-25 to 2026-05-28); halves split at 2024-01-09.
Average constituent coverage of the window: 95.2% of index weight.
Symbols with no daily bars: SKHY.
Composite window return, all days: mean +0.049%.

| # | Measure | Go days | No-go days | Go mean | No-go mean | Difference | t | 1st half | 2nd half | Basket | Passes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | Trend | 669 | 515 | +0.024% | +0.081% | -0.057% | -0.60 | -0.049% | -0.042% | 87% | no: t, cost |
| 2 | Trend strength (ADX) | 505 | 679 | +0.043% | +0.053% | -0.010% | -0.11 | -0.117% | +0.106% | 52% | no: t, halves, cost, basket |
| 3 | Participation (breadth) | 598 | 586 | +0.036% | +0.061% | -0.025% | -0.28 | -0.040% | -0.001% | 56% | no: t, cost, basket |
| 4 | Relative strength (vs QQQ) | 696 | 488 | +0.019% | +0.091% | -0.073% | -0.77 | -0.100% | -0.029% | 75% | no: t, cost |
| 5 | Volatility (calm regime) | 576 | 608 | +0.090% | +0.010% | +0.080% | 0.90 | +0.141% | -0.018% | 69% | no: t, halves, cost |

Best measure by t: 5 (Volatility (calm regime)). Go minus no-go by year: 2021 +0.125%, 2022 +0.074%, 2023 -0.255%, 2024 +0.191%, 2025 -0.121%, 2026 -0.260% (3 positive).

**Verdict: STOP — the build goes back to the operator.** Passed: none.

### SOXL beside the composite (reported, not gated)

SOXL window return against the composite's: beta 2.98, correlation 0.995, 1184 days. SOXL all-days window mean +0.087% before costs.

| # | SOXL go-day mean after 0.10% | SOXL no-go-day mean | Difference |
| --- | --- | --- | --- |
| 1 | -0.083% | +0.179% | -0.162% |
| 2 | -0.020% | +0.093% | -0.013% |
| 3 | -0.055% | +0.131% | -0.086% |
| 4 | -0.104% | +0.218% | -0.222% |
| 5 | +0.110% | -0.029% | +0.239% |

### Overnight split, Composite (reported, not gated)

1176 nights. Mean after hours +0.032%, dark +0.090%, pre-market -0.014%, close to open +0.106%.
Worst 5% of nights (58): median share of the move in the dark stretch 33%; the dark stretch was the largest fall on 23 of 58.

### Overnight split, SOXL (reported, not gated)

1176 nights. Mean after hours +0.057%, dark +0.260%, pre-market -0.113%, close to open +0.208%.
Worst 5% of nights (58): median share of the move in the dark stretch 25%; the dark stretch was the largest fall on 16 of 58.

Extended-hours volume (pre-market before 13:00Z plus after hours from 21:00Z), median across names and days: 1.2% of the day's volume (undercounts by up to an hour in daylight time).

### What it means

- **No measure passes.** All five fail the t-stat bar, and every go-day
  average is under the 0.10% round-trip cost. The best, volatility (a calm
  regime), reached t 0.90 and flipped sign between the halves. So none of the
  five core measures, as specified, picks better windows than taking every
  day.
- **The window itself has no edge after costs.** The composite averaged
  +0.049% across all 1,184 windows, and SOXL +0.087%. Both are below the
  0.10% cost. This matches the daily split
  (`2026-11-29-soxl-overnight-intraday.md`).
- **The data is sound.** SOXL moved 2.98 times the composite in the window,
  correlation 0.995: the composite is what SOXL tracks.
- **Overnight (DECISIONS 42).** On the worst 5% of nights, the median share of
  the composite's fall that happened in the dark stretch (no trading in the
  stack) was 33%, and 25% for SOXL. Most of a bad night's fall happened in
  after hours or pre-market, where an exit is possible, though extended hours
  carry only about 1.2% of the day's volume.
- **What it does not show.** That no intraday rule works: only these five
  rules were tested, on 30-minute windows. Two measures (trend, relative
  strength) leaned the other way (go days worse), but not significantly
  (t −0.60 and −0.77). Reading that as a mean-reversion signal would be a new
  hypothesis found in this data, so it needs its own pre-registration and data
  this study did not use.

History, not a forecast.

## Run log

Every attempt, so the number of tries is known. A data pull that fails before
its data is complete is not a run of the study: no analysis read it.

| # | When (UTC) | Commit | What happened |
| --- | --- | --- | --- |
| 1 | 2026-11-30 00:12 | `cede35d` | Refused by the harness before anything ran: the commit had no scenario file (a branch mistake) |
| 2 | 2026-11-30 00:12–00:33 | `ff615f9` | Data pull only. Daily bars complete (5 pages, 43,017 rows); 30-minute page 1,389 timed out after 60 s, so the pull failed with nothing printed. Alpaca returned far fewer bars per page than estimated (about 1,400 pages, not 120). Fixed: up to four tries per page, and the pull split into two date ranges |
| 3 | 2026-11-30 00:36–00:46 | `4a30b24` | `d14-bars-1`: complete (765 pages, 126,888 rows; every symbol but SKHY), but the data block printed empty: 60,000-character lines exceed the container log's 16 KB line limit. Re-wrapped at 4,000 characters |
| 4 | 2026-11-30 00:46–00:57 | `6af3980` | `d14-bars-1` again: complete, 126,888 rows, the data block intact (checksums match) |
| 5 | 2026-11-30 00:57–01:09 | `0d9e642` | `d14-bars-2`: complete (946 pages, 93,571 rows), checksums match |
| 6 | 2026-11-30 | this commit | The analysis, run once on runs 4 and 5's data. Verdict: STOP |
