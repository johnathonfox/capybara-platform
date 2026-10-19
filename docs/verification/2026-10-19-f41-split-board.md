# F-41 on the paper host, 2026-10-19: today's splits measured on today's share basis

**Date:** 2026-10-19 (Monday), 12:16 ET to 12:21 ET (16:16Z to 16:21Z), during
the regular session, on the ex-date of the six splits that topped the morning's
board.
**Host:** `capybara-paper` (devbox overlay). Every read is read-only: core-api's
board route, the scanner's log and Alpaca's market-data snapshots. No order.
**Build:** every service on `d3f1920` (main after #274, #272 and #275), deployed
16:16Z by ci run 39282907425 (all 14 deployments rolled out, disarm check and
F-16 egress check passed).
**Reads:**
- devbox-diagnostics run 39284663740 (`service=scanner`, 16:16Z to 16:20Z);
- paper-run `f41-board`, run 39284784829, 16:21Z. Its first run (39284320594,
  16:17Z) read the wrong field (`move_pct` is not on the wire; a row carries
  `gap_pct`) and failed on an empty value. It was fixed and re-run; the data in
  both runs agree.

## The scanner reads today's splits and adjusts them

The scanner's first regular pass after the deploy logged:

```
read today's splits   date 2026-10-19  window regular  splits 6
published scan        window regular  scanned 12359  ranked 300  split_adjusted 5
```

Every pass since (16:16Z, 16:17Z, 16:18Z, 16:19Z) published with
`split_adjusted: 5`. The sixth split, INNI (1:200), is not in the scanned
universe: Alpaca answers 404 for its SIP snapshot, so there is nothing to
adjust.

## The board

The regular board at 16:21Z ranks 300 rows; the smallest move it still ranks
is 8.552%. Its top 10 holds no split symbol (SLN +125.5%, WORX +101.8%,
INLF −86.3%, EYPT −86.0%, YMAT, NWGL, SGRX, IRON, AAME, RBNE).

Today's split symbols, against the morning's board (`d4fd60f` and before,
`2026-10-19-scanner-premarket.md`):

| Symbol | Split | Morning board | Now on the board | Reference close now | Unadjusted it would read |
|---|---|---|---|---|---|
| AMTD | 1:60 | #1, +5,164% | off (−2.42%) | 0.4979 × 60 = 29.874 | +5,754.6% |
| CAPS | 1:30 | #2, +3,107% | off (+3.83%) | 0.087 × 30 = 2.61 | +3,014.9% |
| OBAI | 1:20 | #3, +1,913% | off (+0.46%) | 0.1401 × 20 = 2.802 | +1,909.1% |
| FRGT | 1:10 | #4, +877% | #199, −10.3774%, tagged `1:10` | 1.4840 | — |
| GP | 1:5 | #5, +391% | #257, +9.323%, tagged `1:5` | 1.610 | — |
| INNI | 1:200 | — | not scanned (no SIP snapshot) | — | — |

- **On the board:** FRGT and GP publish their reference close on today's basis
  (`prev_close` 1.4840 and 1.610) and carry `"split"`, which the web-ui shows
  as a "split 1:10" tag. Both are ranked where their real moves put them.
- **Off the board:** AMTD, CAPS and OBAI were read from Alpaca's snapshot by
  the scenario, last against `prevDailyBar.c` × the split ratio. Each moved
  less than the board's 8.552% floor, which is why they are not ranked. Not
  because they were dropped.
- The 10 o'clock read of AMTD (−12.3%, in #274) and this one (−2.4%) differ
  because the price moved: 26.21 then, 29.15 now, against the same 29.874.

## Not checked here

- The web-ui's tag was not looked at in a browser. Its decode of the `split`
  key is pinned by `a_split_row_carries_its_ratio_and_others_none`. The board
  is display-only: it sends nothing to the broker.
- A forward split was not on today's calendar. It is covered by
  `a_forward_split_halves_the_reference_and_doubles_its_volume`.
- The pre-market case (`dailyBar` as the reference before the open) was not
  read live today: the fix deployed at 12:16 ET. It is covered by
  `before_the_open_the_daily_bar_is_the_one_adjusted`, and the next split
  ex-date's pre-market board will show it.

No order was placed. The account was not touched.
