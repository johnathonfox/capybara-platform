# `#226`: universe-facts' first run on the paper host

**Date:** 2026-10-17 (Saturday), 14:26Z to 16:14Z.
**Host:** `capybara-paper` (devbox overlay). Read-only: Alpaca's asset list,
Massive's reference and grouped-daily endpoints, then a write to the
marketdata database and Redis. No order, no account state.
**Build:** the job ran `capybara-consolidator:a1adda7` (main after PR #245,
#226's code). The table it writes was created by the consolidator on
`a62fdd6` (PR #249), deployed at 16:02:56Z.
**Driver:** CI's "Run universe-facts once where it never has" step on the
`a1adda7` deploy, which started Job `universe-facts-first-run-a1adda7` at
14:26:09Z. Read with devbox-diagnostics `service=universe-facts`; the first
attempt's log was read from branch `claude/scanner-226-first-run`, whose
diagnostics prints every attempt.

## Attempt 1 (14:26Z to 15:20Z): every read held, the write failed

The run read everything it needed and built every row, then stopped at the
write:

```
Error: replace universe_facts
Caused by: error returned from database: relation "universe_facts" does not exist
```

The consolidator had come up on `a1adda7` at 14:25:59Z and logged
"migrations applied", yet migration 0006 had not run. Its binary predated
0006:
- `sqlx::migrate!` embeds the migration files at compile time;
- cargo does not count a new file in that directory as a reason to rebuild;
- the host's image build keeps its target dir in a BuildKit cache mount.

So a migration-only change shipped a stale consolidator. Reproduced locally:
with a new migration file, `cargo check -v -p consolidator` reported
`Fresh consolidator`.

**Fixed by PR #249** (`a62fdd6`). Every `migrate!` caller gets a build.rs that
tracks its migrations directory: consolidator, core-api, bank-sync, backfill,
universe-facts. With it the same probe reports `Dirty consolidator`.
`scripts/check_migration_rebuilds.py` (CI) fails any caller without one.

## Attempt 2 (15:20Z to 16:14Z): written

The Job's one retry started at 15:20:24Z. #249 deployed at 16:02:56Z, while
it was still reading. The rebuilt consolidator applied 0006 at its start.
CI's first-run step saw the retry running and did not start another. The
retry reached its write at 16:14:26Z with the table in place.

Its log, in order:

| Line | Figures |
|---|---|
| universe read | 14,409 listed by Alpaca; 13,209 on the scanner's venues |
| massive ticker list read | 13,271 tickers; 378 universe symbols not in it (sample: `ABR.PRD ABR.PRE ACP.PRA AGM.PRD …`) |
| volume baseline read | `as_of` **2026-10-16**, oldest 2026-09-21, **20** sessions |
| details | 1,000 a progress line, ~4 min 12 s each; 0 failed throughout |
| details read | fetched **12,831**, failed **0**, other market 7 |
| facts built | rows **13,209**, typed 12,831, with cap 5,887, with shares 8,892, with SIC 5,592, with ADV20 11,439 |
| universe_facts written | rows **13,209**, `min_as_of` = `max_as_of` = **2026-10-16**, with cap 5,887, with ADV20 11,439 |
| redis hash replaced | `facts:universe`, **13,209** fields, TTL 432,000 s (5 days) |

By class (Massive's type) and by cap tier:

| Class | Rows | | Tier | Rows |
|---|---|---|---|---|
| ETF | 5,553 | | nano (< $50M) | 1,012 |
| CS | 5,292 | | micro (< $300M) | 1,224 |
| WARRANT | 429 | | small (< $2B) | 1,622 |
| ADRC | 377 | | mid (< $10B) | 1,109 |
| FUND | 330 | | large | 920 |
| UNIT | 305 | | | |
| SP | 125 | | | |
| ETS | 107 | | | |
| RIGHT | 103 | | | |
| ETV | 90 | | | |
| PFD | 75 | | | |
| ETN | 45 | | | |

## Against the acceptance

- **At least 12k rows: yes, 13,209.** The table read back after the commit
  holds the same count the run built.
- **`as_of` = the last session: yes, 2026-10-16.** That was Friday's session.
  The run started on a Saturday, so the walk started on Saturday and skipped
  the weekend. It found 20 weekday sessions back to 2026-09-21, with no
  holiday in between. Every row carries that date (`min_as_of` =
  `max_as_of`).
- **The Redis hash replaced: yes.** `facts:universe` has 13,209 fields with
  a 5-day TTL.
- **The counts agree with each other:**
  - the tiers sum to 5,887, which is `with_cap`;
  - the classes sum to 12,831, which is `typed`, and also the number of
    details fetched.
  - A tier exists only where a cap does.

## What the numbers say about coverage

- **No type and no details for 378 universe symbols.** Massive's list does
  not carry them under Alpaca's spelling. They are almost all NYSE
  preferreds: Alpaca writes `ABR.PRD`, Massive spells preferreds another
  way. Their rows carry no type, cap, shares or SIC. They also lack an ADV20
  wherever grouped-daily uses Massive's spelling too. A symbol map would close
  it (follow-up, BACKLOG `F-39`).
- **ETFs and funds have no market cap**, as designed: an ETF's missing cap is
  NULL, not a nano-cap. That is why `with_cap` (5,887) is far below `typed`.
- **1,770 symbols have no ADV20**: they did not print in all 20 sessions,
  and a partial average is not reported.
- **7 detail records were from another market** (an OTC line, as `ET`'s is).
  They were not used, so those symbols carry a type and no cap.

## Not shown by this run

- The schedule itself. This run was started by CI, and a run started that
  way does not set the CronJob's `lastSuccessfulTime`. The first scheduled run
  is Monday 2026-10-19 at 20:15 ET.
- Individual values against the vendor. The decoding of cap, shares, SIC and
  the other-market rule is covered by goldens on six captured bodies
  (`crates/context-sources/tests/fixtures/massive`). The baseline and the cap
  bands are covered by units.
