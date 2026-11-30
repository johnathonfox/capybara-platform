# SOXL overnight against intraday, 2016–2026 (computed 2026-11-29)

**Question:** the SOXL desk is long-only and flat before the close. What has
SOXL done in the hours the desk would hold it, against the hours it would not?
- The design is `docs/superpowers/specs/2026-11-27-soxl-desk-design.md`.
- This record is why DECISIONS 36 puts a window study (PLAN D14) ahead of more
  engine work.

**Run:** a read of daily bars, then arithmetic. No paper-run job.
- **Bars:** SOXL `1Day` bars from Alpaca's market-data API, feed `sip`,
  adjustment `all`, 2016-01-04 to 2026-11-27 (2,742 bars), pulled 2026-11-27
  through the operator's Alpaca connector.
- **One bar replaced:** 2026-11-27 was pulled mid-session. It is replaced with
  the final bar from a second pull on 2026-11-29 (open 35.09, high 36.95, low
  32.02, close 36.57).
- **Kept beside this file:** `2026-11-29-soxl-overnight-intraday/soxl_daily.csv`
  (the bars) and `decompose.py`. `python3 decompose.py` reprints every figure
  below.

**Read-only:** market data only. No order was sent and no account was touched.

## Definitions

| Term | Meaning |
| --- | --- |
| Overnight | Yesterday's 4:00pm ET close to today's 9:30am open: `open / previous close − 1` |
| Intraday | Today's open to today's close: `close / open − 1` |
| Sum | The daily returns added up: what a fixed dollar stake, reset each session, would have made as a percent of that stake. The desk risks a fixed dollar amount per trade, so this is the fairer measure for it |
| Compounded | The daily returns multiplied through: what a stake left to ride would have become |
| t-stat | The average divided by its own noise (standard error). Below about 2, the average cannot be told apart from luck |

Sum and compounded differ because large swings drag a compounded result down:
+10% then −10% sums to 0% and compounds to −1%. SOXL's intraday moves have a
standard deviation near 5%, which costs a compounded stake about 0.125% a day.

## Verdict

**The drift has been overnight. The session the desk would trade has had none
that can be told from zero, and it still carried about 60% of the price
swings.**

| Period | Part of day | Average per session | Std dev | t-stat | Sum | Compounded |
| --- | --- | --- | --- | --- | --- | --- |
| 2016-01-05 to 2026-11-27 (2,741 sessions) | Overnight | +0.264% | 4.12% | 3.35 | +723% | +13,237% |
| | Intraday | +0.062% | 5.00% | 0.65 | +171% | −83% |
| 2021-08-26 to 2026-11-27 (1,320 sessions, the current index) | Overnight | +0.210% | 4.82% | 1.58 | +278% | +251% |
| | Intraday | +0.059% | 5.76% | 0.37 | +78% | −76% |

- Over eleven years the overnight average is real and the intraday average is
  not. Since the index switch neither clears a t-stat of 2 on its own; the
  pattern is the same.
- Share of variance: intraday 60% over all history, 59% since the switch.
- The two parts of a session are uncorrelated (+0.03 and +0.01).

### By calendar year, sum of daily returns

| Year | Sessions | Overnight | Intraday |
| --- | --- | --- | --- |
| 2016 | 251 | +72% | +34% |
| 2017 | 251 | +98% | +5% |
| 2018 | 251 | +14% | −25% |
| 2019 | 252 | +84% | +65% |
| 2020 | 253 | +118% | +9% |
| 2021 | 252 | +90% | +28% |
| 2022 | 251 | −108% | −4% |
| 2023 | 250 | +28% | +125% |
| 2024 | 252 | +127% | −88% |
| 2025 | 250 | +66% | +47% |
| 2026 (to 11-27) | 228 | +135% | −25% |

The intraday sum is above zero in 7 of 11 years; the overnight sum in 10.

### Tails

| Measure | All history | Since the switch |
| --- | --- | --- |
| Nights that opened more than 10% down | 47 | 34 |
| Worst night | −30.9% | −21.5% |
| 1st percentile night | −11.9% | −12.7% |
| Sessions that fell more than 10% open to close | 86 | 57 |
| Worst session, open to close | −28.2% | −28.2% |
| 1st percentile session | −14.5% | −16.2% |

## What this does and does not show

- **It shows** that a long-only desk that is flat before the close has had no
  tailwind. Whatever it earns has to come from timing.
- **It is not a case for holding overnight.** A gap is the one loss a stop
  cannot limit, and the table above is the size of that loss. Whether the desk
  ever holds overnight stays an open decision in the design.
- **It does not measure the desk's own window.** The desk would trade from 30
  minutes after the open to 30 minutes before the close. Daily bars show only
  open to close, and the connector returns about 540 intraday bars per call,
  so five years of 30-minute bars was not practical this way. PLAN D14 runs
  that on the platform's own 1-minute store.
- **Everything before 2021-08-25 is SOXL on its old index** (the PHLX
  Semiconductor Sector Index).
- **History, not a forecast.**

## Checks

- **The daily open is the 9:30am print, not a pre-market one.** For the 17
  sessions from 2021-08-25 to 2021-09-17, the daily bar's open was compared
  with the open of that day's 9:30am ET half-hour bar (same API, `30Min`,
  pulled 2026-11-29). They agreed within 0.25% on every day (11 of 17
  exactly, 14 within a cent); the day's first pre-market print differed by up
  to 3.1%. So "overnight" here ends at the regular open.
- **The split multiplies back.** All history: 133.37 (overnight) × 0.1749
  (intraday) = 23.32, which is the last close over the first (36.57 / 1.568),
  a close-to-close gain of 2,232%.
