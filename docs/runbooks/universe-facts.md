# Universe facts: the scanner's nightly reference data

Issue #226, epic #224 (BACKLOG `F-39`). The `universe-facts` CronJob records,
for every symbol the scanner may scan, what the vendors say about it:

| Fact | Source |
|---|---|
| security type (`asset_class`: `CS`, `ETF`, `ADRC`, `PFD`, `UNIT`, `WARRANT`, `RIGHT`, ...) | Massive's ticker list |
| market cap | Massive's ticker details |
| shares outstanding (the share class's own) | Massive's ticker details |
| SIC code | Massive's ticker details |
| cap tier | derived from the cap: nano < $50M, micro < $300M, small < $2B, mid < $10B, large |
| ADV20 | Massive's grouped daily bars, the mean over 20 sessions |

**Depends on the paid Massive plan.** On the free plan this job fails every
night; see `massive-free-plan.md` (BACKLOG `F-50`).

It writes them to two places: the `universe_facts` table in the marketdata
database, and the Redis hash `facts:universe`, which the scanner reads.
Nothing here can be traded. These are vendor symbols and display facts, not
instruments.

**Off by default, on on the paper host.** Base suspends the CronJob, and the
devbox overlay (`capybara-paper`) turns it on. It runs weekdays at 20:15 ET,
after the 20:00 extended close, so the day's bar is final.
The deploy job also starts one run on a host where it has never succeeded
(ci.yml, "Run universe-facts once where it never has").

## What a run does

1. Reads Alpaca's active US equities, and keeps the tradable ones on the
   scanner's venues (`scanner::universe::MAJOR_EXCHANGES`). This is about
   13,200 symbols, warrants included: leaving a warrant off the board is
   the scanner's decision, and its type here is evidence for it.
2. Reads Massive's ticker list (about 14 paged calls) for each ticker's type.
3. Reads Massive's grouped daily bars until it has 20 sessions (about 22
   calls). It starts from today if the extended session has closed, else
   from yesterday, so a run started during the day never counts a
   half-built bar. The newest session is the run's `as_of`.
4. Calls Massive's ticker details for each symbol the list knows (about
   12,800 calls, paced at `MASSIVE_MIN_INTERVAL_MS`, default 250 ms). This
   is about an hour, nearly all of the run.
5. Joins the results, replaces the table in one transaction, and replaces
   the Redis hash by RENAME. The hash has a TTL,
   `UNIVERSE_FACTS_REDIS_TTL_SECS` (default 5 days), so facts from a job that
   stopped read as absent, not as old.

## What NULL means

A fact is NULL when no vendor sent it. It is never zero.

- **No market cap:** ETFs, warrants, units and rights carry none.
- **No type and no size facts:** about 400 symbols, almost all NYSE
  preferreds (`BAC.PRL`) and rights (`XFLH.RT`). Massive spells these
  differently from Alpaca, so they do not join.
- **No size facts, and `other_market` in the log:** Massive answered with a
  record from another market, as it does for `ET` (an OTC line).
- **No ADV20:** the symbol missed one of the 20 sessions (a halt, a new
  listing), so it has no 20-day baseline. ADV20 is also NULL for every symbol
  when the run found fewer than 20 sessions.

`asset_class` is the vendor's type as sent, not a verdict:
- `UNIT` covers partnership units (MNR, a $1.8B partnership) as well as SPAC
  units (ZKPU). `sic_code = '6770'` (blank checks) marks the SPACs.
- Massive also types a few SPAC rights and units as `CS` (HAVAR, OIMAU).
  The scanner's suffix-and-name rule (#225) catches those.

## When a run fails, nothing is written

The previous rows stay, stamped with their own `as_of`. A run stops before
writing when:
- Alpaca's list, Massive's ticker list, or a grouped daily read fails;
- no session is found in 30 weekdays;
- Massive refuses a details call (401/403: the key or the plan changed);
- more than `UNIVERSE_FACTS_MAX_DETAIL_FAILURE_PCT` (default 5) percent of
  details calls fail.

A failure at the write itself (Postgres or Redis) also writes nothing, but
only after the hour of vendor calls. The first run on the paper host
(2026-10-17) failed that way: `relation "universe_facts" does not exist`. The
consolidator had come up on the new commit and logged "migrations applied",
but its binary predated migration 0006. `sqlx::migrate!` embeds the migration
files at compile time, cargo did not count a new file as a reason to rebuild,
and the host's image build keeps its target dir. Every `migrate!` caller now
has a build.rs that tracks its migrations directory, and
`scripts/check_migration_rebuilds.py` (CI) fails a caller without one. If the
table is ever missing again, check the consolidator's binary carries the
migration before re-running this job.

## Checking it

- **Logs:** run the devbox-diagnostics workflow with
  `service=universe-facts`. It prints every attempt of the newest run, oldest
  first: a Job retries once in a new pod, and the first attempt's log holds
  the reason. A good run logs, in order:
  - "universe read";
  - "massive ticker list read" (with `universe_not_in_list` and a sample);
  - "volume baseline read" (`as_of`, the oldest session, `sessions`);
  - "details read" (`fetched`, `failed`, `other_market`);
  - "facts built" (`rows`, `typed`, `with_cap`, `with_adv20`, `by_class`,
    `by_tier`);
  - "universe_facts written" (the table read back after the commit:
    `rows`, `min_as_of`, `max_as_of`);
  - "redis hash replaced".
- **Re-run by hand** (on the host):
  `kubectl -n trading create job --from=cronjob/universe-facts universe-facts-manual-$(date +%s)`
- **Turn it off:** delete the devbox overlay's `universe-facts` patch. Base
  keeps it suspended.

## Env

All of these are optional. The job also uses the keys and connection
settings it shares with other jobs (listed after the table).

| Var | Default | What |
|---|---|---|
| `MASSIVE_MIN_INTERVAL_MS` | 250 | Pace between Massive calls |
| `UNIVERSE_FACTS_MAX_DETAIL_FAILURE_PCT` | 5 | Failed details calls tolerated before the run refuses to write |
| `UNIVERSE_FACTS_REDIS_TTL_SECS` | 432000 (5 days) | Lifetime of `facts:universe`, so a long weekend still has facts |

The shared settings:
- the Massive key and host: `MASSIVE_API_KEY`, `MASSIVE_BASE_URL`;
- the Alpaca keys and hosts: `ALPACA_KEY_ID`, `ALPACA_SECRET_KEY`,
  `ALPACA_TRADING_REST_URL`, `ALPACA_DATA_REST_URL`;
- Redis: `REDIS_URL`;
- Postgres: the `PG*` variables and `MARKETDATA_DB`.
