# ETF look-through S1 on the paper host, 2026-10-25: Finnhub's earnings calendar caps at 1,500 rows

> **Correction (2026-10-26):**
> - **TSEM is in the calendar** (11-02). Its only date fell among the early
>   dates this run's capped answers lost.
> - **The unlisted foreign holdings are six,** 9.29% of SOXX's weight, not
>   seven and 10.33%.
> - **The fix's rerun and the first live scan day are in**
>   `docs/verification/2026-10-26-f47-calendar-fix.md`.
>
> What this run returned is unchanged below.

**Question:** before holdings' earnings are built on Finnhub's market-wide
calendar, does a long window list everything its halves list, and does the
calendar list SOXX's holdings, the foreign ones among them? The design is
`docs/superpowers/specs/2026-10-24-etf-lookthrough-design.md` (§2, "Second
probe").

**Run:** paper-run `etf-calendar-probe`, run 40211726793 (job 121224187902),
16:27:10Z to 16:27:19Z, a Sunday. The harness's idea-scout mode ran image
`capybara-idea-scout:8aeb831` (`idea_scan_dryrun calendar`, merged in #301).
It declared all four keys, as that mode requires; only Finnhub was read.

**Read-only:** only Finnhub's `GET /calendar/earnings`, six requests. No
core-api token, no database, no order: "RESULT read-only; nothing was sent".

## Verdict

**A request answers at most 1,500 rows, and a full page has lost the
window's earliest dates.** That breaks the scout today, not only the
look-through:
- The scout's lookahead (`IDEA_EARNINGS_LOOKAHEAD_DAYS`, 14) is capped too in
  earnings season. From Monday 10-26, the context's window (today to today
  + 14) is this run's first half, which answered exactly 1,500 rows.
- A stock whose report falls in the lost early dates has no `next_earnings`.
  - **The scan's earnings blackout** then passes it (`earnings_blackout(None)`
    is `Ok`).
  - **The gate** flags `EarningsUnknown` instead of `EarningsWithinHorizon`.
- **Fixed on this branch:** the Finnhub adapter splits any window that answers
  a full page until every window is under the cap (`CALENDAR_ROW_CAP`,
  `crates/context-sources/src/finnhub.rs`). The scan, the context and the dry
  run all read the calendar through it. BACKLOG F-47.

## What came back

| Window | Whole | First half | Second half | Distinct (whole / halves) | Only in halves | Only in whole |
|---|---|---|---|---|---|---|
| 10-26 to 11-24, split after 11-09 | **1,500** | **1,500** | **1,500** | 1,493 / 2,990 | **1,497** | 0 |
| 10-05 to 10-23, split after 10-14 | 669 | 136 | 533 | 652 / 652 | 0 | 0 |

- **The forward window is capped three times.** The whole and both halves
  answered exactly 1,500 rows. The whole lost 1,497 (symbol, date) pairs the
  halves list, and listed none they lack.
- **The past window is not capped.** It answered 669 rows, and its halves add
  up to the same 669 and 652 distinct pairs. A past window comes back whole
  while it is under the cap.
- **The cap keeps the latest dates.**
  - **SOXX's holdings in the forward window:**
    - the whole lists ADI 11-23, NVDA 11-17, AMAT 11-12 and CBRS 11-12;
    - only the halves list ALAB 11-03, AMD 11-03, QCOM 11-04, ARM 11-05,
      MCHP 11-05 and MTSI 11-05.
  - Every pair in the printed sample of the 1,497 lost ones is dated 11-03 to
    11-09.
  - The captured calendar fixture (`finnhub/earnings_calendar.json`,
    2026-10-02) is sorted latest date first, so a page cut at 1,500 drops the
    earliest dates.
- **Both halves are at the cap too,** so they are probably short as well. A
  holding missing from the forward window says nothing about whether it
  reports.

## SOXX's holdings

The 30 equities from S0's file (`ishares/soxx_holdings_2026-10-24.csv`):

| Window | Listed |
|---|---|
| 10-26 to 11-24 (capped) | ADI 11-23 (after close), AMAT 11-12 (after close), CBRS 11-12 (time unknown), NVDA 11-17 (after close); in the halves only: ALAB 11-03 (unknown), AMD 11-03 (after close), ARM 11-05 (unknown), MCHP 11-05 (after close), MTSI 11-05 (before open), QCOM 11-04 (after close) |
| 10-05 to 10-23 (whole) | LRCX 10-21 (after close), TXN 10-21 (after close) |

- **The foreign listings:**
  - ARM (United Kingdom) is listed (11-05).
  - TSM, SKHY, ASML, TSEM, ASX, UMC and STM are listed in neither window.
  - The past window is not capped, so for 10-05 to 10-23 their absence is
    real: this calendar did not list them there.
  - Together they are 10.33% of SOXX's weight (S0 record: 3.25 + 2.62 + 1.50 +
    1.04 + 0.90 + 0.61 + 0.41).
  - Whether any of them reported in that window was not checked here.
- **Three holdings carry no report time** (ALAB, ARM, CBRS: `unknown`).

## What this changes

- **The scout (now):** the calendar must not be read in one request in
  earnings season. The adapter's split fixes that for every caller:
  - The cost is more requests through the existing Finnhub pacer. A 15-day
    window at the cap becomes 3 or more.
  - A single day that still fills a page is an error. The scan records it as
    `earnings_calendar_unavailable` and fails open, as for any calendar
    failure.
- **The look-through (S3):**
  - The lookahead can grow past 14 days once the split is in. That costs
    requests, not rows.
  - A holding the calendar does not list counts as unknown weight, never as
    "no earnings". For SOXX that is at least the seven foreign listings,
    10.33%.
  - The brief's coverage line (§3) must say so.
- **The probe itself:** `idea_scan_dryrun calendar` reads through the same
  adapter. Once the split is deployed, a rerun of `etf-calendar-probe`
  verifies it: the whole window should list more than 1,500 rows, and lose
  nothing to its halves.

## Not yet answered

- The rerun after the split deploys (the check above).
- Whether TSM, ASML and the other foreign listings appear under another
  symbol or not at all. That is a question for S3, before their weight is
  counted as unknown.
