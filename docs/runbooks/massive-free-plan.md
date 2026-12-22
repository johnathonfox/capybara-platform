# Massive (Polygon) on the free plan: what breaks, and what to do

**Status: rows 1–3 are resolved by leaving Massive.** Written 2026-12-01 from
a read-only audit. The plan did lapse: universe-facts failed with 429s from
2026-12-03 and `facts:universe` expired. Per F-50 option B (operator
2026-12-08, DECISIONS 46), universe-facts now reads Nasdaq Trader's symbol
directory, SEC EDGAR and Alpaca's daily bars, and calls Massive not at all;
see `universe-facts.md`. Rows 4–8 (idea-scout and the research tools) still
read Massive (BACKLOG `F-50`); rows 4 and 5 now pace to 5 calls a minute.

## The plan change

The key stays valid on the free (Basic) plan, with these limits:

- **5 calls a minute.** Over the limit, HTTP 429.
- **End-of-day data only.** A session's bars are served once that session is
  no longer the current day, i.e. after midnight ET. Before then, a request for
  that day answers HTTP 403.
- Reference data, corporate actions and 2 years of history remain.
- No all-tickers snapshot.

**As of the 2026-11-30 20:15 ET universe-facts run, the key still behaved like
the paid plan:** 12,814 ticker-details calls, 0 failures, and that day's grouped
bars read the same evening (devbox-diagnostics, service=universe-facts). So
nothing had broken at the time of writing.

**How to tell the free plan is in effect:** the universe-facts job is the
canary. The first night it fails with a 403 on the day's grouped bars, or with
429s on ticker details, the free plan applies.

## Every Massive call

| # | Caller | Massive endpoint | When | Calls per run (current pace) | On the free plan | Severity |
|---|---|---|---|---|---|---|
| 1 | `universe-facts` CronJob (`tools/universe-facts`) | Ticker details, one per symbol | Weekdays 20:15 ET | ~12,800, 250 ms apart (`MASSIVE_MIN_INTERVAL_MS`), about 54 min | At 5 a minute that is ~43 hours. The job's `activeDeadlineSeconds` is 7200, so it is killed at 2 h with roughly 600 done. 429s begin in the first minute. The run writes only when every step has its data | **Breaks every night** |
| 2 | `universe-facts` | Grouped daily bars (the whole market) | Same run | ~22 (the day plus 20 sessions of ADV20 baseline) | The day's bars answer **403 until midnight ET**, so the run fails at 20:15 before the rate limit matters | **Breaks every night** |
| 3 | `universe-facts` | Ticker list | Same run | ~14 pages | Fits (about 3 min at 5 a minute) | OK |
| 4 | `idea-scout` morning scan, both funnels | Grouped daily bars for the previous session | Weekdays 08:30 ET | 2 Tue–Fri; up to ~4 Monday (it walks back over the weekend) | The date is fine: the previous session's bars are out after midnight. But the calls go 250 ms apart, so a burst of 4–5 can pass 5 a minute, get a 429 and fail the scan | **At risk**, Mondays most |
| 5 | `idea-scout` context step | Ticker news (report news around earnings) | Per idea, ~5 a day | 1 per idea | Fits when spaced; ideas back to back can 429. A failed source degrades that idea's context, not the scan | Low |
| 6 | `scanner` | All-tickers snapshot | Every pass, when `SCANNER_MASSIVE_SNAPSHOT` is armed | 1 | Off everywhere (devbox sets it `false`). Not in the free plan, so it stays off | None |
| 7 | idea-scan dry-run and replay tools | Grouped daily bars, news | By hand only | Many | Slow at 5 a minute | Low (research tools) |
| 8 | `context_sources::massive` per-symbol daily bars | Daily bars for one symbol | — | — | Built, used by no running service (bars come from Alpaca) | None |

Nothing in the index watch depends on Massive: earnings come from Finnhub,
short volume from FINRA, the market calendar from the broker.

## Knock-on effects

- **Item 1 fails quietly, then hard.** A failed universe-facts run leaves the
  previous night's `universe_facts` rows, stamped with their own `as_of`, so
  nothing looks wrong at first. But the Redis hash `facts:universe` is written
  with a TTL of `UNIVERSE_FACTS_REDIS_TTL_SECS` = 5 days. After five weekdays
  with no good run it expires. The swing funnel of the trade-idea scan reads its
  market-cap and volume filters from that hash, so from then on those facts read
  as absent. Stock search on the site reads the database copy, which only goes
  stale.
- **Scanner backlog `F-39`** assumed paid Massive data (#228's snapshot and the
  reference-data issues that build on it). The free plan rules those parts out.

## What to do if the plan is not renewed

Apply these before the billing period ends (items 1, 2 and 4 matter; the rest
need nothing).

| # | Change |
|---|---|
| 1 | Stop re-reading all ~12,800 symbols nightly. Shares outstanding and SIC barely change: refresh them in rotation, about 3,000 a night (a full pass every 4–5 nights), and recompute market cap daily from the stored shares × the day's close. Or read the same rotation from Finnhub's company profile (60 calls a minute). Either way the 5% detail-failure tolerance (`UNIVERSE_FACTS_MAX_DETAIL_FAILURE_PCT`) has to judge the rotation's slice, not the universe |
| 2 | Move the schedule after midnight ET (the day's bars are then served) and keep the ADV20 baseline in the database, so a run reads one grouped bar instead of ~22. The 04:00 pre-market scan bounds how late it may run |
| 4 | **Done 2026-12-22, as the code's default (12,500 ms).** Set idea-scout's `MASSIVE_MIN_INTERVAL_MS` to at least 12000, so 2–4 calls take under a minute. A setting, not a code change |
| 5 | **Done with 4.** Covered by item 4's pacing, or read report news from Alpaca, which the scan already uses for its main news |
| 6–8 | Nothing |

Every change above is ordinary code and config work under the usual rules: one
small PR, run on the paper host, and the universe-facts run record in
`docs/verification/` shows the first good night on the free plan.

## The other way: drop Massive

If none of the above is worth doing, the alternative is to turn off the
`universe-facts` patch in the devbox overlay (base keeps it suspended) and let
`facts:universe` expire. The swing funnel then loses its cap and volume
filters, and stock search keeps its last facts. That is a design change for the
swing funnel, not a config change, so it needs its own decision.
