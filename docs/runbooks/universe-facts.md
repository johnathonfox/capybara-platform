# Universe facts: the scanner's nightly reference data

Issue #226, epic #224 (BACKLOG `F-39`). The `universe-facts` CronJob records,
for every symbol the scanner may scan, what free sources say about it (F-50
option B, DECISIONS 46; Massive until its plan refused the job, 2026-12-03):

| Fact | Source |
|---|---|
| security type (`asset_class`: `CS`, `ETF`, `ETN`, `ADRC`, `PFD`, `NOTE`, `UNIT`, `WARRANT`, `RIGHT`) | Nasdaq Trader's symbol directory, read from the security's name (`context_sources::symdir::classify`) |
| shares outstanding (the company's) | SEC EDGAR XBRL frames: the cover page's `EntityCommonStockSharesOutstanding`, else `WeightedAverageNumberOfSharesOutstandingBasic` |
| market cap | those shares × this line's newest close, common lines only |
| SIC code | SEC EDGAR submissions, per filer |
| cap tier | derived from the cap: nano < $50M, micro < $300M, small < $2B, mid < $10B, large |
| ADV20 | Alpaca's daily bars, the mean over 20 sessions |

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
2. Reads Nasdaq Trader's two symbol-directory files for each symbol's type.
   Alpaca's spelling (`ABR.PRD`, `BRK.B`, `NE.WSA`) is matched to the
   directory's ACT and CQS spellings (`ABR$D`/`ABRpD`, `NE.WS.A`) by
   `symdir::key`.
3. Reads Alpaca's daily bars for the universe, `UNIVERSE_FACTS_BARS_CHUNK`
   (default 200) symbols a call, about 65 calls. They end at today if the
   extended session has closed, else yesterday, so a run started during the
   day never counts a half-built bar. The newest 20 sessions any symbol
   printed in are the baseline; the newest is the run's `as_of`, and each
   symbol's close in that window prices its cap.
4. Reads SEC EDGAR: the ticker map (`company_tickers_exchange.json`), the
   share-count frames for the current quarter and the three before it (the
   newest value per filer wins), and each matched filer's SIC (about 7,000
   calls, paced at `SEC_MIN_INTERVAL_MS`, default 125 ms; SEC allows ten a
   second). About 15 minutes, most of the run.
5. Joins the results, replaces the table in one transaction, and replaces
   the Redis hash by RENAME. The hash has a TTL,
   `UNIVERSE_FACTS_REDIS_TTL_SECS` (default 5 days), so facts from a job that
   stopped read as absent, not as old.

## What NULL means

A fact is NULL when no source gives it. It is never zero.

- **No market cap, by rule:**
  - anything not typed `CS`: ETFs, ETNs, warrants, units, rights,
    preferreds, notes, and ADRs (the ADR-to-share ratio is unknown);
  - a filer with several listed common lines whose closes are more than 5%
    apart (`MAX_CLASS_PRICE_RATIO`): one company-wide count cannot be split
    between BRK.A and BRK.B, while GOOGL and GOOG are each sized;
  - a share count under 500,000 (`MIN_LISTED_SHARES`, the exchanges'
    continued-listing floor): a filer's scaling slip, such as McDonald's
    706.6 in SEC's 2026-Q3 weighted frame (millions).
- **No cap and no SIC:** SEC's ticker map does not list the symbol (most
  preferreds, which SEC spells `BAC-PL`) or two filers claim the same
  spelling.
- **No type:** the directory does not list the symbol, or two of its
  listings reduce to the same key.
- **No ADV20:** the symbol missed one of the 20 sessions (a halt, a new
  listing), so it has no 20-day baseline. ADV20 is also NULL for every symbol
  when the run found fewer than 20 sessions.

`asset_class` uses Massive's codes, so every consumer reads it unchanged.
Two readings differ from Massive's:
- a partnership's "Common Units" are its equity, `CS` (Massive typed MNR's
  `UNIT` and ET's `CS`); `UNIT` is a SPAC's unit, and `sic_code = '6770'`
  (blank checks) marks SPACs as before;
- `ETN` and `NOTE` (exchange-traded notes, baby bonds) are their own types.

## When a run fails, nothing is written

The previous rows stay, stamped with their own `as_of`. A run stops before
writing when:
- `SEC_USER_AGENT` is unset (checked before any call);
- Alpaca's list, the symbol directory, a daily-bar chunk (after one retry),
  SEC's ticker map or a SEC frame read fails;
- SEC serves no cover-page frame for the last four quarters;
- a source refuses a call (401/403: a key, or SEC's User-Agent rule);
- more than `UNIVERSE_FACTS_MAX_DETAIL_FAILURE_PCT` (default 5) percent of
  SIC calls fail.

A failure at the write itself (Postgres or Redis) also writes nothing, but
only after the source calls. The first run on the paper host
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
  - "symbol directory read" (`typed`, `untyped` and a sample);
  - "volume baseline read" (`as_of`, the oldest session, `sessions`,
    `with_close`);
  - "sec ticker map read" (`matched`), one line per SEC frame, and "sec
    read" (`with_sic`, `failed`, `share_counts`);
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

`SEC_USER_AGENT` is required: the operator's declared client and contact
for SEC's fair-access rule (`Capybara-platform you@example.com`). The deploy
writes it into `trading-secrets` from the `capybara-paper` environment
secret; it is never in code, manifests or logs. The rest are optional.

| Var | Default | What |
|---|---|---|
| `SEC_MIN_INTERVAL_MS` | 125 | Pace between SEC calls (floored at 100: SEC's ten a second) |
| `SEC_WWW_URL`, `SEC_DATA_URL` | `https://www.sec.gov`, `https://data.sec.gov` | SEC hosts |
| `SYMBOL_DIRECTORY_URL` | `https://www.nasdaqtrader.com/dynamic/SymDir` | Nasdaq Trader's directory |
| `UNIVERSE_FACTS_BARS_CHUNK` | 200 | Symbols per Alpaca daily-bar call |
| `UNIVERSE_FACTS_MAX_DETAIL_FAILURE_PCT` | 5 | Failed SIC calls tolerated before the run refuses to write |
| `UNIVERSE_FACTS_REDIS_TTL_SECS` | 432000 (5 days) | Lifetime of `facts:universe`, so a long weekend still has facts |

The shared settings:
- the Alpaca keys and hosts: `ALPACA_KEY_ID`, `ALPACA_SECRET_KEY`,
  `ALPACA_TRADING_REST_URL`, `ALPACA_DATA_REST_URL`, `ALPACA_MIN_INTERVAL_MS`;
- Redis: `REDIS_URL`;
- Postgres: the `PG*` variables and `MARKETDATA_DB`.
