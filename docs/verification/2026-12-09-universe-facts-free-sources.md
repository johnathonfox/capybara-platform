# 2026-12-09 — universe-facts on free sources (F-50 option B), paper host

**Verdict: pass, with a coverage gap stated below.** The first nightly run on
SEC EDGAR, Alpaca and Nasdaq Trader wrote facts. The scanner's boards carry
cap, tier, sector and ADV20 again, and the cap- and volume-based screens
match. Read only: no order sent, nothing changed on the account.

## The run

CronJob run `universe-facts-29946315`, scheduled 2026-12-09 01:15Z (20:15
ET), image `e9ccda8`. Completed in 16 minutes. Read through
devbox-diagnostics run 48208219618.

| Log line | Value |
|---|---|
| universe read | 14,452 listed, 13,190 on the scanner's venues |
| symbol directory read | 13,274 listings; 13,138 typed, 52 untyped |
| volume baseline read | `as_of` 2026-12-08, back to 2026-11-10, 20 sessions; 13,184 with bars, 13,183 with a close |
| sec ticker map read | 10,338 SEC tickers, 7,056 universe symbols matched |
| cover-page frames | CY2026Q4I 452, Q3I 4,167, Q2I 4,409, Q1I 4,553 |
| weighted frames | CY2026Q4 not yet published (404), Q3 4,229, Q2 4,367, Q1 4,473 |
| sec read | 5,968 filers, 5,571 with a SIC, **0 failed**; 5,618 share counts |
| facts built | 13,190 rows; `with_cap` 4,091, `with_sic` 6,613, `with_adv20` 12,450 |
| written | `universe_facts` 13,190 rows, `as_of` 2026-12-08; `facts:universe` 13,190 fields, TTL 5 days |

By class: CS 5,535, ETF 5,778, PFD 449, WARRANT 408, UNIT 313, ADRC 309,
NOTE 172, RIGHT 105, ETN 69.
By tier: large 706, mid 871, small 1,031, micro 770, nano 713.

## The boards

Paper-run `f50b-boards`, run 48355265041, regular session 2026-12-09
(about 17:00Z). The facts are from the run above (`facts_as_of` 2026-12-08).
The pre-market boards were empty, because the paper host was asleep until
about 15:13Z.

- **Default board (300 rows):**

  | Column | Filled |
  |---|---|
  | cap and tier | 133 |
  | sector | 221 |
  | ADV20 | 292 |
  | dollar volume | 300 |

  - Tiers: large 2, mid 7, small 25, micro 32, nano 67.
  - Sectors: eleven seen, Healthcare 45 the most.
- **Screens** (12,389 scanned, 1,487 unrankable):

  | Screen | Rows |
  |---|---|
  | top-movers | 100 |
  | gappers-up | 100 |
  | gappers-down | 100 |
  | big-caps-moving | 100 (the cap of the list) |
  | volume-surge | 61 |
  | halted | 19 |

  Before this run, big-caps-moving and volume-surge both showed 0.
  big-caps-moving opens with MBX, AVAV, CHWY, MOD, NAVN, DNTH, MU and
  KRMN, each tiered mid or large.

## The gap, stated

1. **Fewer capped rows than Massive gave.** 4,091 against 5,887 on
   Massive's first run (2026-10-17); large caps 706 against 920. The
   reasons:
   - ADRs get no cap by rule, since the ADS ratio is unknown.
   - Some foreign and multi-class filers have no un-dimensioned share count
     in SEC's frames.
   - The key bug below.
2. **52 symbols untyped, among them META, GLD and BWA.** An ACT preferred or
   warrant spelling reduced to the same key as a common line (`MET$A`,
   `GL$D`), and both were dropped. Fixed by #372 (merged 2026-12-09 16:50Z),
   which keys the directory by CQS spelling. On the captured directory, 64
   listings were unreachable before the fix and 0 after. **Not yet in the
   facts:** the next nightly run (2026-12-09 20:15 ET) is the first to carry
   it.
3. **No-cap rows on the default board** are mostly leveraged ETPs (MULL, MUU,
   CONL), small foreign filers and SPAC lines, which carry no cap by rule.
   Some are not on SEC's ticker map at all.

## Not shown here

- Pre-market boards on these facts: the host was asleep.
- META, GLD and BWA typed again: that awaits the 2026-12-09 run.
